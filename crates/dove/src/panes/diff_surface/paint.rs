//! Drawing the surface: one element that works out which rows are on
//! screen from the files' sheets and paints them itself. Code rows are
//! quads and shaped lines; headers, fold rows and the few other blocks are
//! ordinary elements, built only while they are on screen.

use std::{borrow::Cow, collections::HashMap, ops::Range, rc::Rc, sync::Arc};

use dove_diff::{Pair, RowKind, Side, SideKind};
use gpui_kit::*;

use super::{
    BodyKind, CODE_GAP, DiffSurface, EDGE, Geometry, LANE, LaneCell, Mark, NUMBER, RULER,
    compute::{FileData, Highlights},
    glyphs::{Glyphs, Laid},
    interact::Span,
    model::{
        HEADER_HEIGHT, ItemKind, LINE_HEIGHT, Mode, display_columns, display_offset, expand_tabs, hanging_indent, row_in_span, wrap_breaks,
    },
    select::Match,
};
use crate::theme::{Tokens, tokens};

/// The edge bar: 3 wide, inset 2 above and below a row's first line.
const BAR_WIDTH: f32 = 3.;
const BAR_INSET: f32 = 2.;
/// Where the bar sits in its column.
const BAR_X: f32 = 5.;
/// Right padding of a line-number column.
const NUMBER_PAD: f32 = 8.;
/// The bar down the lane of a picked line.
const PICK_BAR: f32 = 2.;
/// A line longer than this is shaped in pieces, and only the pieces on
/// screen.
const CHUNK: usize = 1024;
/// Pieces shaped at once for a line with more of them than this.
const SEGMENTS_AT_ONCE: usize = 96;
const SEGMENT_STEP: usize = 32;
/// Shaped lines kept before the ones not on screen are dropped.
const SHAPES_KEPT: usize = 1500;
/// The scrollbar thumb is never shorter than this.
const THUMB_MIN: f32 = 28.;
/// Pair lines longer than this are not compared word by word.
const EMPHASIS_LIMIT: usize = 20_000;

/// One piece of a shaped line: a wrapped row of it, or a chunk of a very
/// long one.
pub(crate) struct Segment {
    pub line: Laid,
    /// The bytes of the drawn text (tabs expanded) it holds.
    pub start: usize,
    pub end: usize,
    /// Where it sits from the code column's left edge.
    pub x: f32,
    /// Which display row of the line it is on.
    pub row: u32,
}

/// A line of one side as drawn.
pub(crate) struct LineShape {
    pub segments: Vec<Segment>,
    /// Bytes of the drawn text that differ from the line's partner.
    pub emphasis: Vec<Range<usize>>,
    pub whitespace_only: bool,
    /// The text as drawn: tabs are spaces to their stops.
    pub text: Arc<str>,
}

impl LineShape {
    /// The spans of each segment that `range` of the drawn text covers:
    /// (display row, x from the code column, width).
    pub fn spans(&self, range: &Range<usize>) -> impl Iterator<Item = (u32, f32, f32)> + '_ {
        let range = range.clone();
        self.segments.iter().filter_map(move |segment| {
            let (start, end) = (range.start.max(segment.start), range.end.min(segment.end));
            (start < end).then(|| {
                let from = f32::from(segment.line.x_for_index(start - segment.start));
                let to = f32::from(segment.line.x_for_index(end - segment.start));
                (segment.row, segment.x + from, to - from)
            })
        })
    }

    /// Where the drawn text ends: the display row and the x from the code
    /// column.
    pub fn end(&self) -> (u32, f32) {
        self.segments.last().map_or((0, 0.), |segment| (segment.row, segment.x + f32::from(segment.line.width())))
    }

    /// The byte of the drawn text at `x` (from the code column) on display
    /// row `row`; `None` where no text is drawn.
    pub fn byte_at(&self, row: u32, x: f32) -> Option<usize> {
        self.segments.iter().filter(|segment| segment.row == row).find_map(|segment| {
            let within = x - segment.x;
            (within >= 0.).then(|| segment.line.index_for_x(px(within))).flatten().map(|index| segment.start + index)
        })
    }

    /// The place between two characters of the drawn text nearest `x` on
    /// display row `row` (the last row it has, for a row past it).
    pub fn boundary_at(&self, row: u32, x: f32) -> usize {
        let row = row.min(self.segments.last().map_or(0, |segment| segment.row));
        if let Some(byte) = self.byte_at(row, x) {
            // Its character's nearer edge.
            let next = byte + self.text[byte..].chars().next().map_or(0, char::len_utf8);
            let segment = self.segments.iter().find(|segment| (segment.start..segment.end).contains(&byte));
            let edge = |at: usize| segment.map_or(0., |segment| segment.x + f32::from(segment.line.x_for_index(at - segment.start)));
            return if x - edge(byte) <= edge(next) - x { byte } else { next };
        }
        // Left of the row's text is its start, right of it its end.
        let mut on_row = self.segments.iter().filter(|segment| segment.row == row);
        match on_row.next() {
            Some(first) if x < first.x => first.start,
            Some(first) => on_row.next_back().unwrap_or(first).end,
            None => self.text.len(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ShapeKey {
    file: u64,
    old: bool,
    line: u32,
    /// The line it is compared with, for emphasis.
    partner: u32,
    /// The first piece shaped, for a line shaped in part.
    window: u32,
}

struct ShapeEntry {
    epoch: (u64, u64),
    used: u64,
    shape: Rc<LineShape>,
}

/// The ten digits in the number font and one colour: every line number is
/// painted from these, so a frame of new rows shapes no numbers.
pub(crate) struct Digits {
    color: Hsla,
    size: Pixels,
    glyphs: Vec<ShapedLine>,
    advance: f32,
}

impl Digits {
    /// Paint `number` with its right edge at `right`.
    fn paint(&self, mut number: u32, right: Point<Pixels>, line_height: Pixels, window: &mut Window, cx: &mut App) {
        let mut x = right.x;
        loop {
            x -= px(self.advance);
            let _ = self.glyphs[(number % 10) as usize].paint(point(x, right.y), line_height, TextAlign::Left, None, window, cx);
            number /= 10;
            if number == 0 {
                break;
            }
        }
    }
}

/// The shaped lines on screen, kept between frames so a frame that shows
/// the same rows shapes nothing.
#[derive(Default)]
pub(crate) struct Shapes {
    lines: HashMap<ShapeKey, ShapeEntry>,
    digits: Vec<Rc<Digits>>,
    /// The code font's glyphs, for laying lines out without shaping them.
    /// `Some(None)` for a font that cannot be laid out by column.
    glyphs: Option<Option<Glyphs>>,
}

impl Shapes {
    fn trim(&mut self, frame: u64) {
        if self.lines.len() > SHAPES_KEPT {
            self.lines.retain(|_, entry| entry.used + 1 >= frame);
        }
    }

    /// The digits in `color`, shaped the first time they are asked for.
    fn digits(&mut self, color: Hsla, t: &Tokens, window: &mut Window) -> Rc<Digits> {
        let size = t.line_number_size;
        if let Some(digits) = self.digits.iter().find(|digits| digits.color == color && digits.size == size) {
            return digits.clone();
        }
        let glyphs: Vec<ShapedLine> = (0..10u8)
            .map(|digit| {
                let run = TextRun {
                    len: 1,
                    font: font(t.mono_font.clone()),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window.text_system().shape_line(SharedString::from(((b'0' + digit) as char).to_string()), size, &[run], None)
            })
            .collect();
        let advance = f32::from(glyphs[0].width);
        let digits = Rc::new(Digits { color, size, glyphs, advance });
        // A theme has a few colours for numbers, not many.
        if self.digits.len() >= 8 {
            self.digits.clear();
        }
        self.digits.push(digits.clone());
        digits
    }
}

/// What a row's side is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Plain,
    Added,
    Removed,
    /// Nothing on this side of a split row.
    Filler,
}

/// One side of a row: the whole row in unified.
pub(crate) struct Cell {
    pub side: Side,
    pub line: usize,
    pub tone: Tone,
    /// Its change was kept: quieter tint, bar and emphasis.
    pub quiet: bool,
    /// The numbers in its columns: old and new in unified, one in split.
    pub numbers: [Option<usize>; 2],
    pub shape: Option<Rc<LineShape>>,
    /// What to say after the line about the newline at the end of the file.
    pub newline: Option<Newline>,
    /// The bytes of the drawn text that are selected, and whether the
    /// selection runs on past the line's end.
    pub selected: Option<(Range<usize>, bool)>,
    /// Picked as a whole line, in the number column.
    pub picked: bool,
    /// What the search found on the line, as bytes of the drawn text, and
    /// whether each is the match the search is at.
    pub found: Vec<(Range<usize>, bool)>,
    /// The name the hover card is about, as bytes of the drawn text.
    pub name: Option<Range<usize>>,
}

impl Cell {
    fn new(side: Side, line: usize, tone: Tone) -> Self {
        Self {
            side,
            line,
            tone,
            quiet: false,
            numbers: [None, None],
            shape: None,
            newline: None,
            selected: None,
            picked: false,
            found: Vec::new(),
            name: None,
        }
    }

    fn is_marked(&self) -> bool {
        self.selected.is_some() || !self.found.is_empty() || self.name.is_some()
    }
}

/// What is marked on the rows of one file in a frame: the selection, what
/// the search found, the name under the hover card.
struct Marks<'a> {
    place: usize,
    span: Option<Span>,
    found: &'a [Match],
    /// Which of `found` the search is at.
    at: Option<usize>,
    name: Option<(Side, usize, Range<usize>)>,
    /// The lines the host is commenting on, of this file.
    commenting: Option<(Side, Range<usize>)>,
}

impl Marks<'_> {
    /// Mark `cell`, on `row` of the mode's numbering and `unified` of the
    /// unified one. `mirrored`: the cell shows the same text as its row's
    /// other side (the old half of an unchanged split row), so what was
    /// found there shows here too.
    fn mark(&self, cell: &mut Cell, row: usize, unified: impl FnOnce() -> usize, mirrored: bool, source: &str) {
        let shown = |offset: usize| display_offset(source, offset);
        if let Some((side, lines)) = &self.commenting
            && *side == cell.side
            && lines.contains(&cell.line)
        {
            cell.picked = true;
        }
        if let Some(span) = &self.span
            && span.side.is_none_or(|side| side == cell.side)
            && span.covers(self.place, row)
        {
            if span.lines {
                cell.picked = true;
            } else {
                let (first, last) = (span.starts_at(self.place, row), span.ends_at(self.place, row));
                let from = if first { span.start.offset.min(source.len()) } else { 0 };
                let to = if last { span.end.offset.min(source.len()).max(from) } else { source.len() };
                if from < to || !last {
                    cell.selected = Some((shown(from)..shown(to), !last));
                }
            }
        }
        if !self.found.is_empty() {
            let unified = unified();
            let first = self.found.partition_point(|found| found.row < unified);
            for (index, found) in self.found[first..].iter().enumerate().take_while(|(_, found)| found.row == unified) {
                if found.side == cell.side || mirrored {
                    cell.found.push((shown(found.range.start)..shown(found.range.end), self.at == Some(first + index)));
                }
            }
        }
        if let Some((side, line, range)) = &self.name
            && *side == cell.side
            && *line == cell.line
        {
            cell.name = Some(shown(range.start)..shown(range.end));
        }
    }
}

/// What a file's last line says when one text ends in a newline and the
/// other does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Newline {
    /// This side's last line has none.
    Missing,
    /// This side's last line has the one the other side lacks.
    Present,
    /// The line is the same on both sides and gained its newline.
    Added,
    /// The line is the same on both sides and lost its newline.
    Removed,
}

/// A row on screen.
pub(crate) struct RowPaint {
    /// The file it is of, and its row in the mode's numbering.
    pub place: usize,
    pub row: usize,
    /// From the top of the viewport, before any slide.
    pub y: f32,
    pub height: f32,
    /// Below the place rows are sliding from.
    pub moving: bool,
    pub cells: [Option<Cell>; 2],
    /// How strongly it is tinted as just shown by a fold (0 to 1).
    pub fresh: f32,
    /// Part of the change the keys last went to.
    pub current: bool,
}

/// An element placed in the viewport.
pub(crate) struct Placed {
    pub element: AnyElement,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub moving: bool,
}

/// The colours a frame paints with.
#[derive(Clone, Copy)]
pub(crate) struct Palette {
    text: Hsla,
    number: Hsla,
    added: Hsla,
    removed: Hsla,
    filler: Hsla,
    fresh: Hsla,
    divider: Hsla,
    thumb: Hsla,
    thumb_active: Hsla,
    dot: Hsla,
    danger: Hsla,
    accent: Hsla,
    /// Selected text.
    selection: Hsla,
    /// The lane and numbers of a picked line.
    picked: Hsla,
    found: Hsla,
    found_at: Hsla,
    /// The name the hover card is about.
    name: Hsla,
}

impl Palette {
    fn new(t: &Tokens) -> Self {
        Self {
            text: t.text,
            number: t.line_number,
            added: t.git_added,
            removed: t.git_deleted,
            filler: t.shadow.opacity(0.32),
            fresh: t.text.opacity(0.045),
            divider: t.border,
            thumb: t.text.opacity(0.14),
            thumb_active: t.text.opacity(0.26),
            dot: t.text_muted,
            danger: t.danger,
            accent: t.accent,
            // The editor's selection colour, lighter: the tints and the
            // emphasis under it still have to read.
            selection: t.accent_border.opacity(0.55),
            picked: t.accent_tint,
            found: t.warning.opacity(0.26),
            found_at: t.warning.opacity(0.6),
            name: t.text.opacity(0.14),
        }
    }
}

/// A stretch of the ruler that marks changes.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct RulerMark {
    top: f32,
    height: f32,
    added: bool,
    removed: bool,
}

/// Everything one frame draws.
pub(crate) struct Plan {
    geometry: Geometry,
    palette: Palette,
    /// Shared with the surface, which finds what the pointer is on in them.
    rows: Rc<Vec<RowPaint>>,
    /// Fold rows, bodies and host rows, then lane marks.
    blocks: Vec<Placed>,
    /// Which of the blocks are the host's rows (measured as they are laid
    /// out), by their keys.
    host_blocks: Vec<(usize, u64)>,
    headers: Vec<Placed>,
    /// The screen y rows slide from, and how far the moving part is off.
    slide: Option<(f32, f32)>,
    scroll_x: f32,
    ruler: Rc<Vec<RulerMark>>,
    thumb: Option<(f32, f32)>,
    thumb_active: bool,
    digits: Rc<Digits>,
    /// The numbers of picked lines.
    digits_picked: Rc<Digits>,
}

impl DiffSurface {
    /// The font the code is drawn in.
    fn code_font(t: &Tokens) -> Font {
        font(t.mono_font.clone())
    }

    /// Work out what is on screen and shape it.
    pub(crate) fn plan(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Plan {
        let t = tokens(cx);
        let geometry = self.geometry;
        let palette = Palette::new(&t);
        let top = self.scroll_top();
        let height = f64::from(geometry.height);
        let slide = self.slide.map(|slide| (slide.at, slide.offset()));
        // Rows that are sliding into place are off from where they belong,
        // so rows from that far outside the viewport may be on screen.
        let reach = f64::from(slide.map_or(0., |(_, offset)| offset.abs()));
        let (from, to) = (top - reach, top + height + reach);
        let screen = |y: f64| (y - top) as f32;
        let moving = |y: f64| slide.is_some_and(|(at, _)| y >= at);

        let mut rows = Vec::new();
        let mut blocks = Vec::new();
        let mut host_blocks = Vec::new();
        let mut headers = Vec::new();
        let width = geometry.width - RULER;
        let span = self.span();

        if self.lead > 0. && top < f64::from(self.lead) {
            let element = self.status_row(cx);
            blocks.push(Placed { element, x: 0., y: screen(0.), width, height: self.lead, moving: false });
        }

        // The header of the file the viewport starts in stays at the top
        // until the next header pushes it out.
        let pinned = self
            .stack
            .file_at((top - f64::from(self.lead)).max(0.))
            .filter(|&place| top >= f64::from(self.lead) && self.file_top(place) < top);
        let first = self.stack.file_at((from - f64::from(self.lead)).max(0.)).unwrap_or(0);
        let mut place = first;
        while place < self.files.len() {
            let file_top = self.file_top(place);
            if file_top >= to {
                break;
            }
            let local = (from - file_top).max(0.);
            let mut index = self.files[place].sheet.item_at(local);
            while index < self.files[place].sheet.items.len() {
                let item = self.files[place].sheet.items[index].clone();
                let item_top = file_top + item.top;
                if item_top >= to {
                    break;
                }
                match &item.kind {
                    ItemKind::Header if pinned == Some(place) => {}
                    ItemKind::Header => {
                        let element = self.header(place, false, window, cx);
                        headers.push(Placed {
                            element,
                            x: 0.,
                            y: screen(item_top),
                            width,
                            height: HEADER_HEIGHT,
                            moving: moving(item_top),
                        });
                    }
                    ItemKind::Rows(rows_span) => {
                        self.plan_rows(place, rows_span, item_top, from, to, top, slide, span, &mut rows, &mut blocks, window, cx)
                    }
                    ItemKind::Fold(region) => {
                        // A fold inside the selection is part of it.
                        let selected = span.is_some_and(|span| span.covers(place, item.row));
                        let element = self.fold_row(place, *region, selected, window, cx);
                        blocks.push(Placed {
                            element,
                            x: 0.,
                            y: screen(item_top),
                            width,
                            height: item.height as f32,
                            moving: moving(item_top),
                        });
                    }
                    ItemKind::Body(body) => {
                        let element = self.body(place, *body, window, cx);
                        blocks.push(Placed {
                            element,
                            x: 0.,
                            y: screen(item_top),
                            width,
                            height: item.height as f32,
                            moving: moving(item_top),
                        });
                    }
                    ItemKind::Host(key) => {
                        if let Some(host) = self.host.clone() {
                            let sheet = &self.files[place].sheet;
                            let below: f64 = sheet.items[..index]
                                .iter()
                                .rev()
                                .take_while(|item| matches!(item.kind, ItemKind::Host(_)))
                                .map(|item| item.height)
                                .sum();
                            let room = super::RowRoom {
                                width: px(width),
                                seam: (geometry.mode == Mode::Split).then(|| px(geometry.cell_x(Side::New))),
                                below: px(below as f32),
                            };
                            let element = (host.row)(*key, room, window, cx);
                            host_blocks.push((blocks.len(), *key));
                            blocks.push(Placed {
                                element,
                                x: 0.,
                                y: screen(item_top),
                                width,
                                height: item.height as f32,
                                moving: moving(item_top),
                            });
                        }
                    }
                }
                index += 1;
            }
            place += 1;
        }

        if let Some(place) = pinned {
            let next = self.file_top(place + 1);
            let y = ((next - top) as f32 - HEADER_HEIGHT).min(0.);
            let element = self.header(place, true, window, cx);
            headers.push(Placed { element, x: 0., y, width, height: HEADER_HEIGHT, moving: false });
        }

        if let Some(span) = span.filter(|span| span.lines)
            && let Some(bar) = self.selection_bar(&span, cx)
        {
            blocks.push(bar);
        }
        let rows = Rc::new(rows);
        self.shown = rows.clone();
        blocks.extend(self.change_bars(cx));
        self.shapes.trim(self.frame);
        let total = self.content_height();
        let thumb = (total > height + 0.5).then(|| {
            let track = geometry.height;
            let size = ((height / total) as f32 * track).max(THUMB_MIN).min(track);
            let at = ((top / (total - height)) as f32).clamp(0., 1.) * (track - size);
            (at, size)
        });
        Plan {
            geometry,
            palette,
            rows,
            blocks,
            host_blocks,
            headers,
            slide: slide.map(|(at, offset)| (screen(at), offset)),
            scroll_x: self.scroll_x,
            ruler: self.ruler(),
            thumb,
            thumb_active: self.thumb_drag.is_some(),
            digits: self.shapes.digits(palette.number, &t, window),
            digits_picked: self.shapes.digits(t.text_secondary, &t, window),
        }
    }

    /// The rows of `span` between `from` and `to` of the content.
    #[allow(clippy::too_many_arguments)]
    fn plan_rows(
        &mut self,
        place: usize,
        span: &Range<usize>,
        span_top: f64,
        from: f64,
        to: f64,
        top: f64,
        slide: Option<(f64, f32)>,
        selection: Option<Span>,
        rows: &mut Vec<RowPaint>,
        blocks: &mut Vec<Placed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = tokens(cx);
        let state = &self.files[place];
        let Some(data) = state.data.clone() else {
            return;
        };
        let (id, serial, epoch) = (state.id, state.serial, (state.epoch, self.shape_epoch));
        let colors = state.colors.clone();
        let wrapped = state.wrapped.clone();
        let wrapped = wrapped.as_deref();
        let (mode, wrap, geometry, frame, scroll_x) = (self.mode, self.wrap, self.geometry, self.frame, self.scroll_x);
        let line_height = f64::from(LINE_HEIGHT);
        let (first, first_top) = row_in_span(span, from - span_top, wrapped);
        // The rows a fold just showed, and where a fold mark goes.
        let fresh = self.fresh.as_ref().filter(|fresh| fresh.file == id).map(|fresh| (fresh.region, fresh.strength()));
        let regions: Vec<(usize, Range<usize>)> = data
            .regions
            .iter()
            .enumerate()
            .filter(|(index, _)| state.open.get(*index).is_some_and(|open| open.is_touched()))
            .map(|(index, region)| (index, region.start(mode)..region.start(mode) + region.len()))
            .filter(|(_, range)| range.start < span.end && range.end > first)
            .collect();
        let marks = state.marks.clone();
        let quiet = |block: Option<usize>| block.is_some_and(|block| marks.get(&data.diff.blocks()[block].id) == Some(&Mark::Kept));
        let summary = data.summary;
        // A last line says so when it lacks the newline its counterpart
        // has, or has the one its counterpart lacks.
        let newline = |side: Side, line: usize, both: bool| {
            if summary.old_missing_final_newline == summary.new_missing_final_newline || line + 1 != data.diff.lines(side).len() {
                return None;
            }
            let missing = match side {
                Side::Old => summary.old_missing_final_newline,
                Side::New => summary.new_missing_final_newline,
            };
            Some(match (both, missing) {
                (true, true) => Newline::Removed,
                (true, false) => Newline::Added,
                (false, true) => Newline::Missing,
                (false, false) => Newline::Present,
            })
        };
        // What the host puts in the lane beside each line.
        let host = self.host.clone();
        // In split the add button shows in the half the pointer is in.
        let hovered = self.hovered.filter(|(file, ..)| *file == id).map(|(_, row, side)| (row, side));
        let found = state.found.clone();
        let marked = Marks {
            place,
            span: selection,
            found: found.as_deref().map_or(&[][..], |found| &found[..]),
            at: self.find.as_ref().and_then(|find| find.current).filter(|(file, _)| *file == id).map(|(_, index)| index),
            name: self.lookup.shown_in(id),
            commenting: self.commenting.as_ref().filter(|(file, ..)| *file == id).map(|(_, side, lines)| (*side, lines.clone())),
        };
        // The rows of the change the keys last went to.
        let current = self.current.filter(|(file, _)| *file == id).and_then(|(_, block)| data.diff.block_with_id(block)).map(|block| {
            let block = &data.diff.blocks()[block];
            match mode {
                Mode::Unified => block.rows.clone(),
                Mode::Split => block.side_rows.clone(),
            }
        });

        let mut y = span_top + first_top;
        let mut shaper = Shaper {
            shapes: &mut self.shapes,
            data: &data,
            colors: colors.as_deref(),
            serial,
            epoch,
            frame,
            geometry,
            wrap,
            scroll_x,
            t: &t,
        };
        let mut push = |row: usize, cells: [Option<Cell>; 2], y: f64, rows: &mut Vec<RowPaint>, window: &mut Window| {
            let display_rows = wrapped.map_or(1, |prefix| prefix[row + 1] - prefix[row]);
            let height = f64::from(display_rows) * line_height;
            let moving = slide.is_some_and(|(at, _)| y >= at);
            let region = regions.iter().find(|(_, range)| range.contains(&row));
            let fresh = match (region, fresh) {
                (Some((index, _)), Some((region, strength))) if *index == region => strength,
                _ => 0.,
            };
            // The first line of an opened fold carries the mark that folds
            // it again, in the lane's place: no add button there (a press
            // folds), and a thread's marker on that line stands over it.
            let fold_here = region.filter(|(_, range)| range.start == row).map(|(index, _)| *index);
            let mut lane_taken = false;
            if let Some(host) = &host {
                for cell in cells.iter().flatten().filter(|cell| cell.tone != Tone::Filler) {
                    let x = if mode == Mode::Split { geometry.cell_x(cell.side) } else { 0. };
                    let under_mark = fold_here.is_some() && x == 0.;
                    let hovered = !under_mark && hovered.is_some_and(|(at, side)| at == row && side.is_none_or(|side| side == cell.side));
                    let lane = LaneCell { file: id, side: cell.side, line: cell.line, hovered };
                    if let Some(element) = (host.lane)(lane, window, cx) {
                        lane_taken |= under_mark;
                        blocks.push(Placed { element, x, y: (y - top) as f32, width: LANE, height: LINE_HEIGHT, moving });
                    }
                }
            }
            if let Some(index) = fold_here
                && !lane_taken
            {
                let element = fold_mark(id, serial, index, &t, cx);
                blocks.push(Placed { element, x: 0., y: (y - top) as f32, width: LANE, height: LINE_HEIGHT, moving });
            }
            let current = current.as_ref().is_some_and(|rows| rows.contains(&row));
            rows.push(RowPaint { place, row, y: (y - top) as f32, height: height as f32, moving, cells, fresh, current });
            height
        };
        match mode {
            Mode::Unified => {
                for (offset, row) in data.diff.rows_in(first..span.end).enumerate() {
                    if y >= to {
                        break;
                    }
                    let (side, line, tone) = match (row.kind, row.old, row.new) {
                        (RowKind::Removed, Some(line), _) => (Side::Old, line, if row.ignored { Tone::Plain } else { Tone::Removed }),
                        (RowKind::Added, _, Some(line)) => (Side::New, line, if row.ignored { Tone::Plain } else { Tone::Added }),
                        (_, _, Some(line)) => (Side::New, line, Tone::Plain),
                        _ => continue,
                    };
                    let segment = first_segment(y, from, line_height);
                    let shape = shaper.shape(side, line, row.pair, segment, window);
                    let both = row.kind == RowKind::Context;
                    let mut cell = Cell {
                        quiet: quiet(row.block),
                        numbers: [row.old, row.new],
                        shape: Some(shape),
                        newline: newline(side, line, both),
                        ..Cell::new(side, line, tone)
                    };
                    marked.mark(&mut cell, first + offset, || first + offset, false, data.line(side, line));
                    y += push(first + offset, [Some(cell), None], y, rows, window);
                }
            }
            Mode::Split => {
                for (offset, row) in data.diff.side_rows_in(first..span.end).enumerate() {
                    if y >= to {
                        break;
                    }
                    let changed = !row.ignored && row.kind != SideKind::Context;
                    let pair = match (row.kind, row.old, row.new, row.block) {
                        (SideKind::Modified, Some(old), Some(_), Some(block)) => data.diff.blocks()[block].pair_of(Side::Old, old),
                        _ => None,
                    };
                    let segment = first_segment(y, from, line_height);
                    // An unchanged row shows one text twice: what is found
                    // in it shows on both halves.
                    let mirrored = row.kind == SideKind::Context && !row.ignored;
                    let mut cell = |side: Side, line: Option<usize>, tone: Tone| match line {
                        Some(line) => {
                            let mut cell = Cell {
                                quiet: quiet(row.block),
                                numbers: [Some(line), None],
                                shape: Some(shaper.shape(side, line, pair, segment, window)),
                                newline: newline(side, line, false),
                                ..Cell::new(side, line, if changed { tone } else { Tone::Plain })
                            };
                            marked.mark(
                                &mut cell,
                                first + offset,
                                || data.diff.row_of(side, line),
                                mirrored && side == Side::Old,
                                data.line(side, line),
                            );
                            cell
                        }
                        None => Cell::new(side, 0, Tone::Filler),
                    };
                    let cells = [Some(cell(Side::Old, row.old, Tone::Removed)), Some(cell(Side::New, row.new, Tone::Added))];
                    y += push(first + offset, cells, y, rows, window);
                }
            }
        }
    }

    /// The marks of the overview ruler: where the changes are along the
    /// whole content, at the scale of the viewport's height. Rebuilt only
    /// when a file's height or the viewport's changed.
    fn ruler(&mut self) -> Rc<Vec<RulerMark>> {
        let track = self.geometry.height;
        if let Some((epoch, height, marks)) = &self.ruler_cache
            && *epoch == self.stack_epoch
            && *height == track
        {
            return marks.clone();
        }
        let total = self.content_height().max(1.);
        // Two flags per two pixels of track: something added, something removed.
        let slots = (track / 2.).ceil().max(1.) as usize;
        let mut flags = vec![0u8; slots];
        let scale = f64::from(track) / total.max(f64::from(track));
        let mut mark = |from: f64, to: f64, flag: u8| {
            let first = ((from * scale / 2.) as usize).min(slots - 1);
            let last = (((to * scale / 2.).ceil() as usize).max(first + 1)).min(slots);
            flags[first..last].iter_mut().for_each(|slot| *slot |= flag);
        };
        for (place, state) in self.files.iter().enumerate() {
            let (Some(data), BodyKind::Rows) = (&state.data, state.body) else {
                continue;
            };
            let file_top = f64::from(self.lead) + self.stack.top(place);
            let blocks = data.diff.blocks();
            let mut next = 0;
            for item in &state.sheet.items {
                let ItemKind::Rows(span) = &item.kind else {
                    continue;
                };
                while next < blocks.len() {
                    let block = &blocks[next];
                    let rows = match self.mode {
                        Mode::Unified => block.rows.clone(),
                        Mode::Split => block.side_rows.clone(),
                    };
                    if rows.start >= span.end {
                        break;
                    }
                    next += 1;
                    if rows.end <= span.start {
                        continue;
                    }
                    let wrapped = state.wrapped.as_deref();
                    let top = file_top + item.top + super::model::rows_height(&(span.start..rows.start.max(span.start)), wrapped);
                    let bottom = file_top + item.top + super::model::rows_height(&(span.start..rows.end.min(span.end)), wrapped);
                    let flag = u8::from(!block.new.is_empty()) | u8::from(!block.old.is_empty()) << 1;
                    mark(top, bottom, flag);
                }
            }
        }
        let mut marks = Vec::new();
        let mut slot = 0;
        while slot < slots {
            let flag = flags[slot];
            let start = slot;
            while slot < slots && flags[slot] == flag {
                slot += 1;
            }
            if flag != 0 {
                marks.push(RulerMark {
                    top: start as f32 * 2.,
                    height: (slot - start) as f32 * 2.,
                    added: flag & 1 != 0,
                    removed: flag & 2 != 0,
                });
            }
        }
        let marks = Rc::new(marks);
        self.ruler_cache = Some((self.stack_epoch, track, marks.clone()));
        marks
    }

    /// Where the thumb puts the scroll when its top is at `y` of the track.
    pub(crate) fn scroll_for_thumb(&self, y: f32) -> f64 {
        let height = f64::from(self.geometry.height);
        let total = self.content_height();
        let track = self.geometry.height;
        let size = ((height / total.max(1.)) as f32 * track).max(THUMB_MIN).min(track);
        if track <= size {
            return 0.;
        }
        f64::from((y / (track - size)).clamp(0., 1.)) * (total - height).max(0.)
    }
}

/// The first piece of a line to shape when the line starts above the
/// drawn range (a wrapped line taller than the viewport).
fn first_segment(row_top: f64, from: f64, line_height: f64) -> usize {
    ((from - row_top) / line_height).max(0.) as usize
}

/// The mark in the lane of the first line a fold showed: folds it again.
fn fold_mark(id: crate::changes::FileId, serial: u64, region: usize, t: &Tokens, cx: &mut Context<DiffSurface>) -> AnyElement {
    use gpui_kit::assets::IconName;
    use gpui_kit::component::{Icon, tooltip::Tooltip};
    let (muted, hover) = (t.text_muted, t.text.opacity(0.08));
    div()
        .id(("diff-fold-mark", serial * 4096 + region as u64))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .block_mouse_except_scroll()
        .cursor_pointer()
        .child(
            div()
                .size(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .hover(move |style| style.bg(hover))
                .child(Icon::new(IconName::FoldVertical).size(px(13.)).text_color(muted)),
        )
        .tooltip(|window, cx| Tooltip::new("Fold these lines again").build(window, cx))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.close_fold(id, region, cx)))
        .into_any_element()
}

/// Shapes the lines of one file for a frame, through the cache.
struct Shaper<'a> {
    shapes: &'a mut Shapes,
    data: &'a Arc<FileData>,
    colors: Option<&'a [Highlights; 2]>,
    serial: u64,
    epoch: (u64, u64),
    frame: u64,
    geometry: Geometry,
    wrap: bool,
    scroll_x: f32,
    t: &'a Tokens,
}

impl Shaper<'_> {
    fn shape(&mut self, side: Side, line: usize, pair: Option<Pair>, first_segment: usize, window: &mut Window) -> Rc<LineShape> {
        let source = self.data.line(side, line);
        let width = self.data.width(side, line);
        let wraps = self.wrap && width > self.geometry.columns;
        // Which pieces of a line in many pieces: the ones around what shows.
        let pieces = if wraps { usize::MAX } else { source.len().div_ceil(CHUNK).max(1) };
        let first_piece = match (wraps, pieces > SEGMENTS_AT_ONCE) {
            (true, _) => first_segment,
            (false, true) => (self.scroll_x / self.geometry.advance.max(1.)) as usize / CHUNK,
            (false, false) => 0,
        };
        let window_start = (first_piece / SEGMENT_STEP).saturating_sub(1) * SEGMENT_STEP;
        let partner = pair.map_or(u32::MAX, |pair| match side {
            Side::Old => pair.new as u32,
            Side::New => pair.old as u32,
        });
        let key = ShapeKey { file: self.serial, old: side == Side::Old, line: line as u32, partner, window: window_start as u32 };
        if let Some(entry) = self.shapes.lines.get_mut(&key)
            && entry.epoch == self.epoch
        {
            entry.used = self.frame;
            return entry.shape.clone();
        }
        let shape = Rc::new(self.build(side, line, source, wraps, window_start, pair, window));
        self.shapes.lines.insert(key, ShapeEntry { epoch: self.epoch, used: self.frame, shape: shape.clone() });
        shape
    }

    fn build(
        &mut self,
        side: Side,
        line: usize,
        source: &str,
        wraps: bool,
        window_start: usize,
        pair: Option<Pair>,
        window: &mut Window,
    ) -> LineShape {
        let shown = expand_tabs(source);
        let tabs = matches!(shown, Cow::Owned(_));
        let to_shown = |offset: usize| if tabs { display_offset(source, offset) } else { offset.min(source.len()) };
        let advance = self.geometry.advance;

        // Where each piece starts in the drawn text, where it sits and on
        // which display row.
        let mut pieces: Vec<(usize, f32, u32)> = vec![(0, 0., 0)];
        if wraps {
            let hang = hanging_indent(source, self.geometry.columns) as f32 * advance;
            pieces.extend(
                wrap_breaks(source, self.geometry.columns).into_iter().enumerate().map(|(row, at)| (to_shown(at), hang, row as u32 + 1)),
            );
        } else if shown.len() > CHUNK {
            let mut at = CHUNK;
            let mut column = 0;
            let mut counted = 0;
            while at < shown.len() {
                while !shown.is_char_boundary(at) {
                    at += 1;
                }
                column += display_columns(&shown[counted..at]);
                counted = at;
                pieces.push((at, column as f32 * advance, 0));
                at += CHUNK;
            }
        }
        let window_end = if pieces.len() > SEGMENTS_AT_ONCE { (window_start + SEGMENTS_AT_ONCE).min(pieces.len()) } else { pieces.len() };
        let window_start = if pieces.len() > SEGMENTS_AT_ONCE { window_start.min(pieces.len() - 1) } else { 0 };

        // The line's coloured spans, in the drawn text.
        let range = self.data.diff.lines(side).range(line);
        let spans: Vec<(Range<usize>, HighlightStyle)> = self
            .colors
            .map(|colors| &colors[usize::from(side == Side::New)])
            .map(|colors| colors.within(&range))
            .unwrap_or_default()
            .iter()
            .filter_map(|(span, style)| {
                let start = (span.start as usize).max(range.start) - range.start;
                let end = (span.end as usize).min(range.end) - range.start;
                (start < end && source.is_char_boundary(start) && source.is_char_boundary(end))
                    .then(|| (to_shown(start)..to_shown(end), *style))
            })
            .collect();

        let base = DiffSurface::code_font(self.t);
        let run = |len: usize, style: Option<&HighlightStyle>| TextRun {
            len,
            font: match style {
                Some(style) => {
                    Font { weight: style.font_weight.unwrap_or(base.weight), style: style.font_style.unwrap_or(base.style), ..base.clone() }
                }
                None => base.clone(),
            },
            color: style.and_then(|style| style.color).unwrap_or(self.t.text),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mut segments = Vec::with_capacity(window_end - window_start);
        let mut next_span = 0;
        for index in window_start..window_end {
            let (start, x, row) = pieces[index];
            let end = pieces.get(index + 1).map_or(shown.len(), |piece| piece.0);
            let mut runs = Vec::new();
            let mut at = start;
            while next_span < spans.len() && spans[next_span].0.end <= start {
                next_span += 1;
            }
            for (span, style) in &spans[next_span..] {
                if span.start >= end {
                    break;
                }
                let (from, to) = (span.start.max(at), span.end.min(end));
                if from > at {
                    runs.push(run(from - at, None));
                }
                if to > from {
                    runs.push(run(to - from, Some(style)));
                    at = to;
                }
            }
            if end > at {
                runs.push(run(end - at, None));
            }
            let text = &shown[start..end];
            let glyphs = match &mut self.shapes.glyphs {
                Some(Some(glyphs)) if glyphs.is_for(&base, self.t.mono_size) => Some(glyphs),
                slot => slot.insert(Glyphs::new(base.clone(), self.t.mono_size, window)).as_mut(),
            };
            let line = match glyphs.and_then(|glyphs| glyphs.lay(text, &runs, window)) {
                Some(line) => line,
                None => Laid::Shaped(window.text_system().shape_line(SharedString::from(text.to_owned()), self.t.mono_size, &runs, None)),
            };
            segments.push(Segment { line, start, end, x, row });
        }

        let (emphasis, whitespace_only) = match pair {
            Some(pair)
                if source.len() <= EMPHASIS_LIMIT
                    && self
                        .data
                        .line(
                            match side {
                                Side::Old => Side::New,
                                Side::New => Side::Old,
                            },
                            match side {
                                Side::Old => pair.new,
                                Side::New => pair.old,
                            },
                        )
                        .len()
                        <= EMPHASIS_LIMIT =>
            {
                let (ranges, whitespace_only) = self.data.emphasis(side, &pair);
                (
                    ranges
                        .into_iter()
                        .map(|range| to_shown(range.start)..to_shown(range.end))
                        .filter(|range| range.start < range.end)
                        .collect(),
                    whitespace_only,
                )
            }
            _ => (Vec::new(), false),
        };
        LineShape { segments, emphasis, whitespace_only, text: Arc::from(shown.as_ref()) }
    }
}

/// The surface as an element: it fills the room it is given.
pub(crate) struct SurfaceElement {
    view: Entity<DiffSurface>,
}

impl SurfaceElement {
    pub fn new(view: Entity<DiffSurface>) -> Self {
        Self { view }
    }
}

/// A frame ready to paint.
pub(crate) struct Frame {
    hitbox: Hitbox,
    /// The code of each cell: the pointer is a text cursor over it.
    code: Vec<Hitbox>,
    plan: Plan,
}

impl IntoElement for SurfaceElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for SurfaceElement {
    type RequestLayoutState = ();
    type PrepaintState = Frame;

    fn id(&self) -> Option<ElementId> {
        Some("diff-rows".into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Frame {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let t = tokens(cx);
        let font_id = window.text_system().resolve_font(&DiffSurface::code_font(&t));
        let advance = window.text_system().advance(font_id, t.mono_size, 'm').map_or(7.5, |advance| f32::from(advance.width));
        let (mut plan, again) = self.view.update(cx, |this, cx| {
            let again = this.begin_frame(bounds, advance, cx);
            (this.plan(window, cx), again)
        });
        if again {
            window.request_animation_frame();
        }
        // Under the blocks, which take the pointer where they are.
        let geometry = plan.geometry;
        let sides: &[Side] = if geometry.mode == Mode::Split { &[Side::Old, Side::New] } else { &[Side::Old] };
        let code = sides
            .iter()
            .map(|&side| {
                let left = geometry.cell_x(side) + geometry.code;
                let width = (geometry.cell_x(side) + geometry.cell_width(side) - left).max(0.);
                window.insert_hitbox(
                    Bounds::new(bounds.origin + point(px(left), px(0.)), size(px(width), bounds.size.height)),
                    HitboxBehavior::Normal,
                )
            })
            .collect();
        let (static_mask, moving_mask) = masks(bounds, plan.slide);
        let slide = plan.slide.map_or(0., |(_, offset)| offset);
        let mut measured = Vec::new();
        for (index, placed) in plan.blocks.iter_mut().enumerate().chain(plan.headers.iter_mut().map(|placed| (usize::MAX, placed))) {
            let y = placed.y + if placed.moving { slide } else { 0. };
            let origin = bounds.origin + point(px(placed.x), px(y));
            // A host's row is as tall as it wants to be; the sheet takes
            // that height from the next frame on.
            let host = plan.host_blocks.iter().find(|(block, _)| *block == index).map(|(_, key)| *key);
            let height = if host.is_some() { AvailableSpace::MinContent } else { AvailableSpace::Definite(px(placed.height)) };
            let laid = placed.element.layout_as_root(size(AvailableSpace::Definite(px(placed.width)), height), window, cx);
            if let Some(key) = host
                && (f32::from(laid.height) - placed.height).abs() > 0.5
            {
                measured.push((key, f32::from(laid.height)));
            }
            let mask = if placed.moving { moving_mask } else { static_mask };
            window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
                placed.element.prepaint_at(origin, window, cx);
            });
        }
        if !measured.is_empty() {
            self.view.update(cx, |this, _| this.host_measured(measured));
            window.request_animation_frame();
        }
        Frame { hitbox, code, plan }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        frame: &mut Frame,
        window: &mut Window,
        cx: &mut App,
    ) {
        let plan = &mut frame.plan;
        let (static_mask, moving_mask) = masks(bounds, plan.slide);
        let slide = plan.slide.map_or(0., |(_, offset)| offset);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for moving in [false, true] {
                let mask = if moving { moving_mask } else { static_mask };
                if mask.size.height <= px(0.) {
                    continue;
                }
                let shift = if moving { slide } else { 0. };
                window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
                    paint_rows(plan, bounds, moving, shift, window, cx);
                    for placed in plan.blocks.iter_mut().filter(|placed| placed.moving == moving) {
                        placed.element.paint(window, cx);
                    }
                });
            }
            for moving in [true, false] {
                let mask = if moving { moving_mask } else { static_mask };
                window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
                    for placed in plan.headers.iter_mut().filter(|placed| placed.moving == moving) {
                        placed.element.paint(window, cx);
                    }
                });
            }
            paint_ruler(plan, bounds, window);
        });
        for code in &frame.code {
            window.set_cursor_style(CursorStyle::IBeam, code);
        }
        self.listen(&frame.hitbox, bounds, window);
    }
}

/// The part of `bounds` above the place rows slide from, and the part at
/// and below it. Without a slide everything is in the first.
fn masks(bounds: Bounds<Pixels>, slide: Option<(f32, f32)>) -> (Bounds<Pixels>, Bounds<Pixels>) {
    match slide {
        Some((at, _)) => {
            let at = px(at).clamp(px(0.), bounds.size.height);
            (
                Bounds::new(bounds.origin, size(bounds.size.width, at)),
                Bounds::new(bounds.origin + point(px(0.), at), size(bounds.size.width, bounds.size.height - at)),
            )
        }
        None => (bounds, Bounds::new(bounds.origin, size(bounds.size.width, px(0.)))),
    }
}

/// Paint the code rows of the moving or of the still part.
fn paint_rows(plan: &Plan, bounds: Bounds<Pixels>, moving: bool, shift: f32, window: &mut Window, cx: &mut App) {
    let geometry = plan.geometry;
    let palette = plan.palette;
    let line_height = px(LINE_HEIGHT);
    let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
    let rect = |x: f32, y: f32, width: f32, height: f32| Bounds::new(at(x, y), size(px(width), px(height)));
    let sides = match geometry.mode {
        Mode::Unified => &[Side::Old][..],
        Mode::Split => &[Side::Old, Side::New][..],
    };

    // Tints, marks and bars first, then every number, then the code of
    // each cell under one mask: quads and glyphs each stay in a batch.
    for row in plan.rows.iter().filter(|row| row.moving == moving) {
        let y = row.y + shift;
        if row.fresh > 0. {
            window.paint_quad(fill(rect(0., y, geometry.width - RULER, row.height), palette.fresh.opacity(row.fresh)));
        }
        // The seam between the halves runs beside code rows only: fold rows
        // and cards span both.
        if geometry.mode == Mode::Split {
            window.paint_quad(fill(rect(geometry.cell, y, 1., row.height), palette.divider));
        }
        for (cell, &side) in row.cells.iter().zip(sides) {
            let Some(cell) = cell else {
                continue;
            };
            let (x, width) = (geometry.cell_x(side), geometry.cell_width(side));
            let color = match cell.tone {
                Tone::Filler => {
                    window.paint_quad(fill(rect(x, y, width, row.height), palette.filler));
                    continue;
                }
                Tone::Plain => None,
                Tone::Added => Some(palette.added),
                Tone::Removed => Some(palette.removed),
            };
            let (tint, emphasis, bar) = match (cell.quiet, cell.tone) {
                (true, Tone::Added) => (0.04, 0.14, 0.45),
                (true, _) => (0.04, 0.15, 0.45),
                (false, Tone::Added) => (0.10, 0.30, 1.),
                (false, _) => (0.10, 0.32, 1.),
            };
            if let Some(color) = color {
                window.paint_quad(fill(rect(x, y, width, row.height), color.opacity(tint)));
                let bar_x = x + geometry.code - CODE_GAP - EDGE + BAR_X;
                window.paint_quad(
                    fill(rect(bar_x, y + BAR_INSET, BAR_WIDTH, row.height - 2. * BAR_INSET), color.opacity(bar)).corner_radii(px(1.5)),
                );
            }
            // A picked line tints its lane and numbers; the change the
            // keys are on has the bar alone.
            if cell.picked {
                window.paint_quad(fill(rect(x, y, geometry.code - CODE_GAP - EDGE, row.height), palette.picked));
            }
            if cell.picked || row.current {
                window.paint_quad(fill(
                    rect(x + LANE - PICK_BAR - 1., y, PICK_BAR, row.height),
                    palette.accent.opacity(if cell.picked { 1. } else { 0.55 }),
                ));
            }
            let Some(shape) = &cell.shape else {
                continue;
            };
            let emphasized = color.filter(|_| !shape.emphasis.is_empty());
            if emphasized.is_none() && !cell.is_marked() {
                continue;
            }
            let code_x = x + geometry.code - plan.scroll_x;
            let clip = rect(x + geometry.code - 2., y, (width - geometry.code + 2.).max(0.), row.height);
            let line_top = |display_row: u32| y + display_row as f32 * LINE_HEIGHT;
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                if let Some((range, runs_on)) = &cell.selected {
                    for (display_row, from, span) in shape.spans(range) {
                        window.paint_quad(fill(rect(code_x + from, line_top(display_row), span, LINE_HEIGHT), palette.selection));
                    }
                    // The line's end is selected too: a column after it.
                    if *runs_on {
                        let (display_row, end) = shape.end();
                        window
                            .paint_quad(fill(rect(code_x + end, line_top(display_row), geometry.advance, LINE_HEIGHT), palette.selection));
                    }
                }
                if let Some(color) = emphasized {
                    for range in &shape.emphasis {
                        for (display_row, from, span) in shape.spans(range) {
                            let top = line_top(display_row) + BAR_INSET;
                            window.paint_quad(
                                fill(rect(code_x + from - 1., top, span + 2., LINE_HEIGHT - 2. * BAR_INSET), color.opacity(emphasis))
                                    .corner_radii(px(3.)),
                            );
                        }
                    }
                    if shape.whitespace_only {
                        paint_space_dots(shape, code_x, y, palette.dot, bounds, window);
                    }
                }
                let pill = |from: f32, display_row: u32, span: f32| {
                    rect(code_x + from - 1., line_top(display_row) + BAR_INSET, span + 2., LINE_HEIGHT - 2. * BAR_INSET)
                };
                for (range, at) in &cell.found {
                    for (display_row, from, span) in shape.spans(range) {
                        window.paint_quad(
                            fill(pill(from, display_row, span), if *at { palette.found_at } else { palette.found }).corner_radii(px(2.)),
                        );
                    }
                }
                if let Some(range) = &cell.name {
                    for (display_row, from, span) in shape.spans(range) {
                        window.paint_quad(fill(pill(from, display_row, span), palette.name).corner_radii(px(3.)));
                    }
                }
            });
        }
    }

    for row in plan.rows.iter().filter(|row| row.moving == moving) {
        let y = row.y + shift;
        for (cell, &side) in row.cells.iter().zip(sides) {
            let Some(cell) = cell else {
                continue;
            };
            let x = geometry.cell_x(side);
            let digits = if cell.picked { &plan.digits_picked } else { &plan.digits };
            for (column, number) in cell.numbers.iter().enumerate() {
                let Some(number) = number else {
                    continue;
                };
                let right = x + LANE + NUMBER * (column as f32 + 1.) - NUMBER_PAD;
                digits.paint(*number as u32 + 1, at(right, y), line_height, window, cx);
            }
        }
    }

    for &side in sides {
        let (x, width) = (geometry.cell_x(side), geometry.cell_width(side));
        let code = Bounds::new(at(x + geometry.code - 2., 0.), size(px((width - geometry.code + 2.).max(0.)), bounds.size.height));
        window.with_content_mask(Some(ContentMask { bounds: code }), |window| {
            let index = usize::from(side == Side::New && geometry.mode == Mode::Split);
            for row in plan.rows.iter().filter(|row| row.moving == moving) {
                let Some(cell) = &row.cells[index] else {
                    continue;
                };
                let Some(shape) = &cell.shape else {
                    continue;
                };
                let y = row.y + shift;
                let code_x = x + geometry.code - plan.scroll_x;
                let mut end = 0.;
                for segment in &shape.segments {
                    let top = y + segment.row as f32 * LINE_HEIGHT;
                    if top + LINE_HEIGHT < 0. || top > geometry.height {
                        continue;
                    }
                    let left = code_x + segment.x;
                    end = left + f32::from(segment.line.width());
                    if left > geometry.width || end < x {
                        continue;
                    }
                    segment.line.paint(at(left, top), line_height, window, cx);
                }
                if let Some(newline) = cell.newline {
                    let last = y + row.height - LINE_HEIGHT;
                    paint_newline(newline, end.max(code_x), last, plan, bounds, window, cx);
                }
            }
        });
        // A change of nothing but whitespace says so at the right edge.
        let index = usize::from(side == Side::New && geometry.mode == Mode::Split);
        for row in plan.rows.iter().filter(|row| row.moving == moving) {
            if let Some(cell) = &row.cells[index]
                && cell.tone == Tone::Removed
                && cell.shape.as_ref().is_some_and(|shape| shape.whitespace_only)
            {
                let label = shaped_label("whitespace only", palette.dot, window, cx);
                let pill_width = f32::from(label.width) + 12.;
                let pill = rect(x + width - pill_width - 10., row.y + shift + 2.5, pill_width, 16.);
                window.paint_quad(fill(pill, palette.text.opacity(0.07)).corner_radii(px(5.)));
                let _ = label.paint(pill.origin + point(px(6.), px(0.)), px(16.), TextAlign::Left, None, window, cx);
            }
        }
    }
}

/// A dot in the middle of every space of a whitespace-only change, so the
/// change can be seen.
fn paint_space_dots(shape: &LineShape, code_x: f32, y: f32, color: Hsla, bounds: Bounds<Pixels>, window: &mut Window) {
    for range in &shape.emphasis {
        for segment in &shape.segments {
            let (start, end) = (range.start.max(segment.start), range.end.min(segment.end));
            for offset in start..end {
                if shape.text.as_bytes().get(offset) != Some(&b' ') {
                    continue;
                }
                let left = f32::from(segment.line.x_for_index(offset - segment.start));
                let right = f32::from(segment.line.x_for_index(offset + 1 - segment.start));
                let center = point(
                    px(code_x + segment.x + (left + right) / 2. - 1.),
                    px(y + segment.row as f32 * LINE_HEIGHT + LINE_HEIGHT / 2. - 1.),
                );
                window.paint_quad(fill(Bounds::new(bounds.origin + center, size(px(2.), px(2.))), color).corner_radii(px(1.)));
            }
        }
    }
}

/// The note after a file's last line about the newline at its end: stated
/// on the line that lacks it, a return mark on the line that has it.
fn paint_newline(newline: Newline, x: f32, y: f32, plan: &Plan, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let (text, color) = match newline {
        Newline::Missing => ("No newline at end of file", plan.palette.danger),
        Newline::Present => ("\u{21b5}", plan.palette.added),
        Newline::Added => ("\u{21b5} Newline added at end of file", plan.palette.added),
        Newline::Removed => ("Newline removed from end of file", plan.palette.danger),
    };
    let label = shaped_label(text, mix_ink(plan.palette.text, color), window, cx);
    let width = f32::from(label.width) + 12.;
    let pill = Bounds::new(bounds.origin + point(px(x + 8.), px(y + 2.5)), size(px(width), px(16.)));
    window.paint_quad(fill(pill, color.opacity(0.16)).corner_radii(px(5.)));
    let _ = label.paint(pill.origin + point(px(6.), px(0.)), px(16.), TextAlign::Left, None, window, cx);
}

/// Text ink leaning toward `color`, for a label on that colour's tint.
fn mix_ink(text: Hsla, color: Hsla) -> Hsla {
    crate::panes::mix(text, color, 0.6)
}

fn shaped_label(text: &'static str, color: Hsla, window: &mut Window, cx: &mut App) -> ShapedLine {
    let t = tokens(cx);
    let run =
        TextRun { len: text.len(), font: font(t.ui_font.clone()), color, background_color: None, underline: None, strikethrough: None };
    window.text_system().shape_line(SharedString::new_static(text), px(11.), &[run], None)
}

/// The overview ruler and the scrollbar thumb over it.
fn paint_ruler(plan: &Plan, bounds: Bounds<Pixels>, window: &mut Window) {
    let palette = plan.palette;
    let left = bounds.origin.x + bounds.size.width - px(RULER);
    for mark in plan.ruler.iter() {
        let top = bounds.origin.y + px(mark.top);
        if mark.removed {
            window.paint_quad(fill(Bounds::new(point(left + px(2.), top), size(px(4.), px(mark.height))), palette.removed.opacity(0.7)));
        }
        if mark.added {
            window.paint_quad(fill(Bounds::new(point(left + px(6.), top), size(px(4.), px(mark.height))), palette.added.opacity(0.7)));
        }
    }
    if let Some((top, height)) = plan.thumb {
        let thumb = Bounds::new(point(left + px(1.), bounds.origin.y + px(top)), size(px(RULER - 2.), px(height)));
        window.paint_quad(fill(thumb, if plan.thumb_active { palette.thumb_active } else { palette.thumb }).corner_radii(px(4.)));
    }
}

impl SurfaceElement {
    /// The surface's own mouse handling: the wheel, the scrollbar, and the
    /// pointer over rows.
    fn listen(&self, hitbox: &Hitbox, bounds: Bounds<Pixels>, window: &mut Window) {
        let view = self.view.clone();
        let wheel = hitbox.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !wheel.should_handle_scroll(window) {
                return;
            }
            let mut delta = event.delta.pixel_delta(window.line_height());
            if event.modifiers.shift && delta.x == px(0.) {
                delta = point(delta.y, px(0.));
            }
            let eased = matches!(event.delta, ScrollDelta::Lines(_));
            view.update(cx, |this, cx| this.scroll_by(delta, eased, cx));
            cx.stop_propagation();
        });

        let view = self.view.clone();
        let down = hitbox.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !down.is_hovered(window) {
                return;
            }
            let position = event.position - bounds.origin;
            view.update(cx, |this, cx| this.mouse_down(event, position, window, cx));
        });

        let view = self.view.clone();
        let over = hitbox.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let position = event.position - bounds.origin;
            let hovered = over.is_hovered(window);
            view.update(cx, |this, cx| this.mouse_move(event, position, hovered, window, cx));
        });

        let view = self.view.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let position = event.position - bounds.origin;
            view.update(cx, |this, cx| this.mouse_up(event, position, window, cx));
        });
    }
}

impl DiffSurface {
    /// The file and row (in the mode's numbering) at a place of the
    /// viewport, when a code row is there.
    pub(crate) fn row_at(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        let y = self.scroll_top() + f64::from(f32::from(position.y)) - f64::from(self.lead);
        if y < 0. {
            return None;
        }
        let place = self.stack.file_at(y)?;
        let state = &self.files[place];
        let local = y - self.stack.top(place);
        if local >= state.sheet.height {
            return None;
        }
        let item = &state.sheet.items[state.sheet.item_at(local)];
        let ItemKind::Rows(span) = &item.kind else {
            return None;
        };
        Some((place, row_in_span(span, local - item.top, state.wrapped.as_deref()).0))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        let (x, y) = (f32::from(position.x), f32::from(position.y));
        if x >= self.geometry.width - RULER {
            // On the thumb: drag it. Beside it: bring the thumb's middle there.
            let total = self.content_height();
            let height = f64::from(self.geometry.height);
            if total <= height {
                return;
            }
            let track = self.geometry.height;
            let size = ((height / total) as f32 * track).max(THUMB_MIN).min(track);
            let top = ((self.scroll_top() / (total - height)) as f32).clamp(0., 1.) * (track - size);
            let grab = if (top..top + size).contains(&y) { y - top } else { size / 2. };
            self.thumb_drag = Some(grab);
            let target = self.scroll_for_thumb(y - grab);
            self.scroll_to(target, false, cx);
            cx.stop_propagation();
            return;
        }
        self.press(event, position, window, cx);
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, position: Point<Pixels>, hovered: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(grab) = self.thumb_drag {
            if event.pressed_button != Some(MouseButton::Left) {
                self.thumb_drag = None;
                cx.notify();
                return;
            }
            let target = self.scroll_for_thumb(f32::from(position.y) - grab);
            self.scroll_to(target, false, cx);
            return;
        }
        if self.is_dragging() {
            if event.pressed_button == Some(MouseButton::Left) {
                self.drag_to(position, cx);
            } else {
                self.release(cx);
            }
            return;
        }
        self.pointer = hovered.then_some(position);
        let side = self.geometry.side_at(f32::from(position.x));
        let at = if hovered { self.row_at(position).map(|(place, row)| (self.files[place].id, row, side)) } else { None };
        self.pointer_at(at, cx);
        self.look_up(hovered.then_some(position), window, cx);
        self.hover_change(position, hovered, cx);
    }

    fn mouse_up(&mut self, _: &MouseUpEvent, _: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        if self.thumb_drag.take().is_some() {
            cx.notify();
        }
        self.release(cx);
    }
}
