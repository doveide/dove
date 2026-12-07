//! The row model of the diff surface: what is on which row and how tall it
//! is, with no UI types in it.
//!
//! A file's rows come from `dove-diff` and are never cut. What this module
//! adds is the layout a view needs to draw only what is on screen: display
//! columns and where a long line wraps (the code font is monospace, so a
//! wrapped line's height comes from its columns and nothing is shaped to
//! learn it), which unchanged runs are folded and how far each is open, and
//! a [`Sheet`] per file: its header, row spans, fold rows and blocks with a
//! running top, so the row at an offset and the offset of a row are binary
//! searches. Selections and find matches are defined here too, against rows
//! and lines, so they hold whatever is folded.

use std::{borrow::Cow, ops::Range};

use dove_diff::{Diff, LineIndex, RowKind, Side};

/// A code row.
pub const LINE_HEIGHT: f32 = 21.;
/// A file header.
pub const HEADER_HEIGHT: f32 = 36.;
/// A fold row.
pub const FOLD_HEIGHT: f32 = 28.;
/// The row of actions above a change, in a narrow diff.
pub const STRIP_HEIGHT: f32 = 28.;
/// Lines of unchanged code kept around each change.
pub const CONTEXT: usize = 3;
/// What Up and Down open at most, and with Shift.
pub const FOLD_STEP: usize = 10;
pub const FOLD_STEP_LARGE: usize = 50;
/// Columns between tab stops.
const TAB: u32 = 4;
/// The narrowest a wrapped line gets.
const MIN_WRAP_COLUMNS: u32 = 8;

/// How the two sides are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// One column: removed rows, then added rows.
    Unified,
    /// Old on the left, new on the right.
    Split,
}

/// How many columns `c` takes in a monospace font.
pub fn char_columns(c: char) -> u32 {
    let code = c as u32;
    if code < 0x7f {
        return u32::from(code >= 0x20);
    }
    // Combining marks and joiners take no column of their own.
    if matches!(code, 0x0300..=0x036f | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfeff) {
        return 0;
    }
    // East Asian wide and fullwidth forms, and emoji.
    if matches!(
        code,
        0x1100..=0x115f
            | 0x2e80..=0x303e
            | 0x3041..=0x33ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xa000..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe30..=0xfe4f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1f64f
            | 0x1f900..=0x1f9ff
            | 0x20000..=0x3fffd
    ) {
        return 2;
    }
    1
}

/// The columns `c` takes when it starts at `column`: a tab runs to the next
/// tab stop.
pub(super) fn advance(c: char, column: u32) -> u32 {
    if c == '\t' { TAB - column % TAB } else { char_columns(c) }
}

/// How many columns `line` takes.
pub fn display_columns(line: &str) -> u32 {
    if line.is_ascii() && !line.as_bytes().contains(&b'\t') {
        // Control characters are rare enough in text to count as columns.
        return line.len() as u32;
    }
    line.chars().fold(0, |column, c| column + advance(c, column))
}

/// The columns of the whitespace `line` starts with.
pub fn indent_columns(line: &str) -> u32 {
    let mut column = 0;
    for c in line.chars() {
        if c != ' ' && c != '\t' {
            break;
        }
        column += advance(c, column);
    }
    column
}

/// `line` as drawn: each tab replaced by the spaces to its tab stop.
pub fn expand_tabs(line: &str) -> Cow<'_, str> {
    if !line.as_bytes().contains(&b'\t') {
        return Cow::Borrowed(line);
    }
    let mut shown = String::with_capacity(line.len() + 8);
    let mut column = 0;
    for c in line.chars() {
        let width = advance(c, column);
        if c == '\t' {
            shown.extend(std::iter::repeat_n(' ', width as usize));
        } else {
            shown.push(c);
        }
        column += width;
    }
    Cow::Owned(shown)
}

/// The byte in [`expand_tabs`]`(line)` that byte `offset` of `line` is drawn
/// at.
pub fn display_offset(line: &str, offset: usize) -> usize {
    if !line.as_bytes().contains(&b'\t') {
        return offset.min(line.len());
    }
    let (mut column, mut shown) = (0, 0);
    for (at, c) in line.char_indices() {
        if at >= offset {
            break;
        }
        let width = advance(c, column);
        shown += if c == '\t' { width as usize } else { c.len_utf8() };
        column += width;
    }
    shown
}

/// Where `line` breaks when it is wrapped to `columns`: the byte offsets at
/// which the second and later rows start. The later rows hang under the
/// line's own indentation, so they have that much less room; a row breaks
/// after its last whitespace when that leaves more than half of it, else at
/// the last character that fits.
pub fn wrap_breaks(line: &str, columns: u32) -> Vec<usize> {
    let columns = columns.max(MIN_WRAP_COLUMNS);
    let hang = hanging_indent(line, columns);
    let mut breaks = Vec::new();
    // The row being filled: where it starts, how wide it may be, the column
    // reached, and the last place it may break (byte, column there).
    let (mut room, mut column) = (columns, 0u32);
    let mut row_start = 0;
    let mut soft: Option<(usize, u32)> = None;
    // Tab stops count from the start of the line whatever the row.
    let mut absolute = 0u32;
    for (at, c) in line.char_indices() {
        let width = advance(c, absolute);
        absolute += width;
        if column + width > room && at > row_start {
            let (cut, carried) = match soft {
                Some((cut, cut_column)) if cut > row_start && cut_column * 2 > room => (cut, column - cut_column),
                _ => (at, 0),
            };
            breaks.push(cut);
            row_start = cut;
            room = columns - hang;
            column = carried;
            soft = None;
        }
        column += width;
        if c == ' ' || c == '\t' {
            soft = Some((at + c.len_utf8(), column));
        }
    }
    breaks
}

/// The columns the continuation rows of a wrapped `line` are indented by.
pub fn hanging_indent(line: &str, columns: u32) -> u32 {
    indent_columns(line).min(columns.max(MIN_WRAP_COLUMNS) / 2)
}

/// How many rows a line of `width` columns takes when wrapped to `columns`.
/// `line` is asked for only when it does wrap.
pub fn wrap_rows<'a>(width: u32, columns: u32, line: impl FnOnce() -> &'a str) -> u32 {
    if width <= columns.max(MIN_WRAP_COLUMNS) { 1 } else { wrap_breaks(line(), columns).len() as u32 + 1 }
}

/// One side of a file as the row model needs it: its lines and how wide
/// each is.
#[derive(Clone, Copy)]
pub struct SideLines<'a> {
    pub text: &'a str,
    pub lines: &'a LineIndex,
    /// [`display_columns`] of every line.
    pub widths: &'a [u32],
}

impl SideLines<'_> {
    fn rows(&self, line: usize, columns: u32) -> u32 {
        wrap_rows(self.widths[line], columns, || self.lines.line(self.text, line))
    }
}

/// [`display_columns`] of every line of `text`.
pub fn line_widths(text: &str, lines: &LineIndex) -> Vec<u32> {
    (0..lines.len()).map(|line| display_columns(lines.line(text, line))).collect()
}

/// With wrapping on: how many display rows come before each row of the
/// diff, in `mode`'s numbering (one more entry than rows). `None` when no
/// line is wider than `columns`, which is the usual case and costs a scan of
/// the widths only. In split, `columns` is the room of one half and a row is
/// as tall as its taller side.
pub fn wrap_prefix(diff: &Diff, mode: Mode, old: SideLines<'_>, new: SideLines<'_>, columns: u32) -> Option<Vec<u32>> {
    let columns = columns.max(MIN_WRAP_COLUMNS);
    if old.widths.iter().chain(new.widths).all(|&width| width <= columns) {
        return None;
    }
    let mut prefix = Vec::with_capacity(1 + diff.row_count().max(diff.side_row_count()));
    let mut total = 0u32;
    prefix.push(0);
    match mode {
        Mode::Unified => {
            for row in diff.rows() {
                total += match (row.kind, row.old, row.new) {
                    (RowKind::Removed, Some(line), _) => old.rows(line, columns),
                    (_, _, Some(line)) => new.rows(line, columns),
                    _ => 1,
                };
                prefix.push(total);
            }
        }
        Mode::Split => {
            for row in diff.side_rows() {
                let left = row.old.map_or(1, |line| old.rows(line, columns));
                let right = row.new.map_or(1, |line| new.rows(line, columns));
                total += left.max(right);
                prefix.push(total);
            }
        }
    }
    Some(prefix)
}

/// A run of unchanged rows that starts folded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldRegion {
    /// The rows in the unified view.
    pub rows: Range<usize>,
    /// The rows in the side-by-side view (as many).
    pub side_rows: Range<usize>,
    pub old: Range<usize>,
    pub new: Range<usize>,
    /// The line that opens the block the run is in ("impl GutterWatcher").
    pub label: Option<String>,
}

impl FoldRegion {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// The region's first row in `mode`'s numbering.
    pub fn start(&self, mode: Mode) -> usize {
        match mode {
            Mode::Unified => self.rows.start,
            Mode::Split => self.side_rows.start,
        }
    }
}

/// The runs of a diff that fold: unchanged code further than [`CONTEXT`]
/// lines from every change, when there is more of it than a fold row would
/// save.
pub fn fold_regions(diff: &Diff, new: &str) -> Vec<FoldRegion> {
    diff.folds(CONTEXT)
        .into_iter()
        .filter(|fold| fold.rows.len() > CONTEXT)
        .map(|fold| FoldRegion {
            label: enclosing_block(new, diff.new_lines(), &fold.new),
            rows: fold.rows,
            side_rows: fold.side_rows,
            old: fold.old,
            new: fold.new,
        })
        .collect()
}

/// How far up [`enclosing_block`] looks.
const BLOCK_SEARCH: usize = 4000;
/// The longest label it gives.
const BLOCK_LABEL: usize = 64;

/// The line that opens the block `hidden` is in: the nearest line above
/// the first line after the run that is indented less than it.
fn enclosing_block(text: &str, lines: &LineIndex, hidden: &Range<usize>) -> Option<String> {
    let after = (hidden.end..lines.len()).find(|&line| !lines.line(text, line).trim().is_empty())?;
    let indent = indent_columns(lines.line(text, after));
    if indent == 0 {
        return None;
    }
    let from = after.saturating_sub(BLOCK_SEARCH);
    let opener = (from..after).rev().map(|line| lines.line(text, line)).find(|line| {
        let trimmed = line.trim();
        // A closing bracket or an attribute opens nothing.
        !trimmed.is_empty() && indent_columns(line) < indent && trimmed.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_')
    })?;
    let label = opener.trim().trim_end_matches(['{', '(', ':', '[']).trim_end();
    let label = match label.char_indices().nth(BLOCK_LABEL) {
        Some((cut, _)) => &label[..cut],
        None => label,
    };
    (!label.is_empty()).then(|| label.to_owned())
}

/// How far a fold is open: rows shown from its top (Down continues from the
/// change above) and from its bottom (Up continues from the change below).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FoldOpen {
    pub top: usize,
    pub bottom: usize,
}

impl FoldOpen {
    /// The rows still hidden, counted from the region's first.
    pub fn hidden(&self, len: usize) -> Range<usize> {
        let start = self.top.min(len);
        let end = len.saturating_sub(self.bottom).max(start);
        start..end
    }

    pub fn is_touched(&self) -> bool {
        self.top > 0 || self.bottom > 0
    }

    /// Open the whole region.
    pub fn open_all(&mut self, len: usize) {
        self.top = len;
        self.bottom = 0;
    }

    /// Show `count` more rows from the top.
    pub fn open_down(&mut self, count: usize, len: usize) {
        self.top = (self.top + count).min(len.saturating_sub(self.bottom));
    }

    /// Show `count` more rows from the bottom.
    pub fn open_up(&mut self, count: usize, len: usize) {
        self.bottom = (self.bottom + count).min(len.saturating_sub(self.top));
    }
}

/// How far fold `open` of a region of `len` rows must be open to show row
/// `offset` of it with `context` rows beyond it: opened from whichever end
/// is nearer, never closing what is open already.
pub fn reveal_in_fold(open: FoldOpen, len: usize, offset: usize, context: usize) -> FoldOpen {
    let hidden = open.hidden(len);
    if !hidden.contains(&offset) {
        return open;
    }
    let mut opened = open;
    if offset - hidden.start <= hidden.end - 1 - offset {
        // From the top down to the row and its context below it.
        opened.top = (offset + 1 + context).min(len.saturating_sub(open.bottom));
    } else {
        // From the bottom up to the row and its context above it.
        opened.bottom = (len - offset.saturating_sub(context)).min(len.saturating_sub(open.top));
    }
    opened
}

/// How many of the hidden `lines` Down opens: to the end of the block that
/// starts there, `most` at the most.
pub fn step_down(text: &str, index: &LineIndex, lines: Range<usize>, most: usize) -> usize {
    step(lines.clone().map(|line| index.line(text, line)), lines.len(), most)
}

/// How many of the hidden `lines` Up opens, counting from the last: back to
/// the start of the block that ends there, `most` at the most.
pub fn step_up(text: &str, index: &LineIndex, lines: Range<usize>, most: usize) -> usize {
    step(lines.clone().rev().map(|line| index.line(text, line)), lines.len(), most)
}

/// Walk `lines` away from a change and stop after the line that closes the
/// first block met: one indented less than where the walk began, or one
/// back at that indentation after deeper lines.
fn step<'a>(lines: impl Iterator<Item = &'a str>, len: usize, most: usize) -> usize {
    let most = most.min(len);
    let mut base = None;
    let mut deeper = false;
    for (taken, line) in lines.take(most).enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let indent = indent_columns(line);
        let Some(base) = base else {
            base = Some(indent);
            continue;
        };
        if indent < base || (indent == base && deeper) {
            return taken + 1;
        }
        deeper |= indent > base;
    }
    most
}

/// A block of a file's sheet that is not code rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Body {
    /// Rows not read yet.
    Skeleton,
    /// One line about the file with one action: a binary file's sizes, a
    /// generated file's reason, a read that failed.
    Note,
    /// Before and after pictures.
    Image,
    /// The code editor on the new side of the file, while it is edited.
    Editor,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemKind {
    Header,
    /// Code rows, in the mode's numbering.
    Rows(Range<usize>),
    /// The fold row of a region, by index.
    Fold(usize),
    Body(Body),
    /// A row the host supplies, by its key.
    Host(u64),
    /// The row of actions above a change (a narrow diff's), by the
    /// change's first row.
    Strip(usize),
}

/// One stretch of a file's sheet. Offsets are `f64`: a file of a million
/// rows is past what `f32` places to the pixel.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub kind: ItemKind,
    /// From the top of the file.
    pub top: f64,
    pub height: f64,
    /// The first row at or after the item: where its rows start, the first
    /// row a fold row hides, the row after a host row.
    pub row: usize,
}

/// A row the host puts after a code row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostRow {
    /// The row it follows, in the mode's numbering.
    pub after: usize,
    pub key: u64,
    pub height: f32,
}

/// What a file's sheet is built from.
pub struct SheetInput<'a> {
    pub mode: Mode,
    /// Rows in the mode's numbering.
    pub rows: usize,
    pub regions: &'a [FoldRegion],
    pub open: &'a [FoldOpen],
    /// [`wrap_prefix`] for the mode, when lines wrap.
    pub wrapped: Option<&'a [u32]>,
    /// Sorted by the row they follow.
    pub hosts: &'a [HostRow],
    /// The first rows of the changes that get a row of actions above them,
    /// sorted.
    pub strips: &'a [usize],
}

/// The laid-out rows of one file: its items top to bottom with running
/// tops, so finding the row at an offset is a binary search however long
/// the file is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    pub items: Vec<Item>,
    pub height: f64,
}

impl Sheet {
    fn push(&mut self, kind: ItemKind, height: f64, row: usize) {
        self.items.push(Item { kind, top: self.height, height, row });
        self.height += height;
    }

    /// Add a span of rows, joining it to the span before it when the two
    /// meet (the fold between them is fully open).
    fn push_rows(&mut self, rows: Range<usize>, wrapped: Option<&[u32]>) {
        let height = rows_height(&rows, wrapped);
        if let Some(Item { kind: ItemKind::Rows(before), height: before_height, .. }) = self.items.last_mut()
            && before.end == rows.start
        {
            before.end = rows.end;
            *before_height += height;
            self.height += height;
            return;
        }
        let start = rows.start;
        self.push(ItemKind::Rows(rows), height, start);
    }

    /// A header and nothing under it (a collapsed file).
    pub fn header_only() -> Self {
        let mut sheet = Sheet::default();
        sheet.push(ItemKind::Header, f64::from(HEADER_HEIGHT), 0);
        sheet
    }

    /// A header and one block of `height`.
    pub fn with_body(body: Body, height: f32) -> Self {
        let mut sheet = Sheet::header_only();
        sheet.push(ItemKind::Body(body), f64::from(height), 0);
        sheet
    }

    /// A header and the rows of a diff: every row is in a span or behind a
    /// fold row, in order.
    pub fn of_rows(input: &SheetInput<'_>) -> Self {
        let mut sheet = Sheet::header_only();
        let mut hosts = input.hosts.iter().peekable();
        let mut strips = input.strips.iter().copied().peekable();
        let mut cursor = 0;
        let mut span = |sheet: &mut Sheet, mut rows: Range<usize>| {
            // A host row splits the span after the row it follows; the rows
            // of several hosts after one row follow each other. A strip
            // splits it before its change's first row, after the host rows
            // of the row above.
            let mut placed = None;
            loop {
                let host = hosts.peek().copied().filter(|host| host.after < rows.end);
                let strip = strips.peek().copied().filter(|&row| row < rows.end);
                match (host, strip) {
                    (Some(host), strip) if strip.is_none_or(|row| host.after < row) => {
                        hosts.next();
                        if host.after < rows.start && placed != Some(host.after) {
                            // Its row is folded away: the fold row stands for it.
                            continue;
                        }
                        if placed != Some(host.after) {
                            sheet.push_rows(rows.start..host.after + 1, input.wrapped);
                        }
                        sheet.push(ItemKind::Host(host.key), f64::from(host.height), host.after + 1);
                        rows.start = host.after + 1;
                        placed = Some(host.after);
                    }
                    (_, Some(row)) => {
                        strips.next();
                        if row < rows.start {
                            // Folded away, or already above an earlier span.
                            continue;
                        }
                        if row > rows.start {
                            sheet.push_rows(rows.start..row, input.wrapped);
                        }
                        sheet.push(ItemKind::Strip(row), f64::from(STRIP_HEIGHT), row);
                        rows.start = row;
                        placed = None;
                    }
                    _ => break,
                }
            }
            if !rows.is_empty() {
                sheet.push_rows(rows, input.wrapped);
            }
        };
        for (index, region) in input.regions.iter().enumerate() {
            let start = region.start(input.mode);
            let hidden = input.open.get(index).copied().unwrap_or_default().hidden(region.len());
            let hidden = start + hidden.start..start + hidden.end;
            span(&mut sheet, cursor..hidden.start);
            if !hidden.is_empty() {
                sheet.push(ItemKind::Fold(index), f64::from(FOLD_HEIGHT), hidden.start);
            }
            cursor = hidden.end;
        }
        span(&mut sheet, cursor..input.rows);
        sheet
    }

    /// The item at `y` from the top of the file (the last one past the end).
    pub fn item_at(&self, y: f64) -> usize {
        self.items.partition_point(|item| item.top + item.height <= y).min(self.items.len().saturating_sub(1))
    }

    /// The item that shows `row`, when it is not folded away.
    pub fn item_of_row(&self, row: usize) -> Option<usize> {
        // The last item that starts at or before the row: its span, or the
        // fold row hiding it.
        let item = self.items.partition_point(|item| item.row <= row).checked_sub(1)?;
        matches!(&self.items[item].kind, ItemKind::Rows(rows) if rows.contains(&row)).then_some(item)
    }

    /// The top of `row` from the top of the file, when it is not folded away.
    pub fn row_top(&self, row: usize, wrapped: Option<&[u32]>) -> Option<f64> {
        let item = &self.items[self.item_of_row(row)?];
        let ItemKind::Rows(rows) = &item.kind else {
            return None;
        };
        Some(item.top + rows_height(&(rows.start..row), wrapped))
    }

    /// The top (from the top of the file) and height of the host's row
    /// `key`, when it is laid out (its line not folded away).
    pub fn host_item(&self, key: u64) -> Option<(f64, f64)> {
        self.items.iter().find(|item| item.kind == ItemKind::Host(key)).map(|item| (item.top, item.height))
    }
}

/// The height of a span of rows.
pub fn rows_height(rows: &Range<usize>, wrapped: Option<&[u32]>) -> f64 {
    let lines = match wrapped {
        Some(prefix) => (prefix[rows.end] - prefix[rows.start]) as usize,
        None => rows.len(),
    };
    lines as f64 * f64::from(LINE_HEIGHT)
}

/// The row of the span `rows` at `y` from the span's top, and that row's
/// own top from the span's top.
pub fn row_in_span(rows: &Range<usize>, y: f64, wrapped: Option<&[u32]>) -> (usize, f64) {
    let height = f64::from(LINE_HEIGHT);
    let line = (y.max(0.) / height).min(f64::from(u32::MAX)) as u32;
    let last = rows.end.saturating_sub(1).max(rows.start);
    match wrapped {
        Some(prefix) => {
            let base = prefix[rows.start];
            // The last row whose first display row is at or above `line`.
            let after = prefix[rows.start..rows.end].partition_point(|&before| before - base <= line);
            let row = (rows.start + after.saturating_sub(1)).min(last);
            (row, f64::from(prefix[row] - base) * height)
        }
        None => {
            let row = (rows.start + line as usize).min(last);
            (row, (row - rows.start) as f64 * height)
        }
    }
}

/// Running tops of the files of a change: `tops[i]` is where file `i`
/// starts and the last entry is the height of everything.
#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    tops: Vec<f64>,
}

impl Default for Stack {
    fn default() -> Self {
        Self::new([])
    }
}

impl Stack {
    pub fn new(heights: impl IntoIterator<Item = f64>) -> Self {
        let mut tops = vec![0.];
        let mut total = 0f64;
        for height in heights {
            total += height;
            tops.push(total);
        }
        Self { tops }
    }

    pub fn len(&self) -> usize {
        self.tops.len() - 1
    }

    pub fn total(&self) -> f64 {
        *self.tops.last().unwrap_or(&0.)
    }

    pub fn top(&self, file: usize) -> f64 {
        self.tops[file.min(self.len())]
    }

    /// The file at `y` (the last one past the end); `None` without files.
    pub fn file_at(&self, y: f64) -> Option<usize> {
        let files = self.len();
        (files > 0).then(|| self.tops[1..].partition_point(|&end| end <= y).min(files - 1))
    }
}

/// The line a row of the unified view shows, and from which side.
pub fn unified_line(diff: &Diff, row: usize) -> (Side, usize) {
    let row = diff.row(row);
    match (row.kind, row.old, row.new) {
        (RowKind::Removed, Some(line), _) => (Side::Old, line),
        (_, _, Some(line)) => (Side::New, line),
        (_, Some(line), None) => (Side::Old, line),
        _ => (Side::New, 0),
    }
}


/// The line `row` shows in `mode`. In split a row has a line per side and
/// `side` picks one; in unified a row has one line and `side` is ignored.
pub fn row_line(diff: &Diff, mode: Mode, side: Side, row: usize) -> Option<(Side, usize)> {
    match mode {
        Mode::Unified => (row < diff.row_count()).then(|| unified_line(diff, row)),
        Mode::Split => {
            let row = (row < diff.side_row_count()).then(|| diff.side_row(row))?;
            match side {
                Side::Old => row.old.map(|line| (Side::Old, line)),
                Side::New => row.new.map(|line| (Side::New, line)),
            }
        }
    }
}

/// The first line of the new side that `sheet` shows at or below `y` (from
/// the top of the file), and the top of its row: the line that stays where
/// it is when a file's rows give way to its editor. Fold rows and rows of
/// removed lines are passed over.
pub fn first_new_line(sheet: &Sheet, diff: &Diff, mode: Mode, wrapped: Option<&[u32]>, y: f64) -> Option<(usize, f64)> {
    sheet.items[sheet.item_at(y)..].iter().find_map(|item| {
        let ItemKind::Rows(rows) = &item.kind else {
            return None;
        };
        let (first, _) = row_in_span(rows, y - item.top, wrapped);
        (first..rows.end).find_map(|row| match row_line(diff, mode, Side::New, row) {
            Some((Side::New, line)) => Some((line, sheet.row_top(row, wrapped)?)),
            _ => None,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_diff::DiffOptions;

    fn numbered(count: usize) -> String {
        (0..count).map(|line| format!("line {line}\n")).collect()
    }

    /// `count` lines with the lines in `changed` replaced.
    fn edited(count: usize, changed: &[usize]) -> (String, String) {
        let old = numbered(count);
        let new = (0..count).map(|line| if changed.contains(&line) { format!("changed {line}\n") } else { format!("line {line}\n") }).collect();
        (old, new)
    }

    fn sheet(diff: &Diff, new: &str, mode: Mode, open: &[FoldOpen], hosts: &[HostRow]) -> (Sheet, Vec<FoldRegion>) {
        let regions = fold_regions(diff, new);
        let rows = match mode {
            Mode::Unified => diff.row_count(),
            Mode::Split => diff.side_row_count(),
        };
        let sheet = Sheet::of_rows(&SheetInput { mode, rows, regions: &regions, open, wrapped: None, hosts, strips: &[] });
        (sheet, regions)
    }

    const LINE: f64 = LINE_HEIGHT as f64;

    /// Every row is in exactly one span or behind exactly one fold row, in
    /// order, and the tops run on from one item to the next.
    fn covered(sheet: &Sheet, regions: &[FoldRegion], open: &[FoldOpen], mode: Mode) -> usize {
        let mut next = 0;
        let mut top = 0.;
        for item in &sheet.items {
            assert_eq!(item.top, top);
            top += item.height;
            match &item.kind {
                ItemKind::Rows(rows) => {
                    assert_eq!(rows.start, next);
                    next = rows.end;
                }
                ItemKind::Fold(index) => {
                    let region = &regions[*index];
                    let hidden = open.get(*index).copied().unwrap_or_default().hidden(region.len());
                    assert_eq!(region.start(mode) + hidden.start, next);
                    next = region.start(mode) + hidden.end;
                }
                _ => {}
            }
        }
        assert_eq!(sheet.height, top);
        next
    }

    #[test]
    fn a_jump_opens_a_fold_from_its_nearer_end_far_enough_for_the_line_and_its_context() {
        let shut = FoldOpen::default();
        // Row 10 of 100 is nearer the top: open down to it and 3 more.
        assert_eq!(reveal_in_fold(shut, 100, 10, 3), FoldOpen { top: 14, bottom: 0 });
        assert_eq!(shut.hidden(100).start, 0);
        assert!(!reveal_in_fold(shut, 100, 10, 3).hidden(100).contains(&13));
        // Row 90 is nearer the bottom: open up to 3 above it.
        let up = reveal_in_fold(shut, 100, 90, 3);
        assert_eq!(up, FoldOpen { top: 0, bottom: 13 });
        assert_eq!(up.hidden(100), 0..87);
        // What is open stays open, and the near end counts from what is hidden.
        let half = FoldOpen { top: 40, bottom: 0 };
        assert_eq!(reveal_in_fold(half, 100, 45, 3), FoldOpen { top: 49, bottom: 0 });
        assert_eq!(reveal_in_fold(half, 100, 20, 3), half);
        // Near the far end the context stops at the region's edge, and the
        // two ends never cross.
        assert_eq!(reveal_in_fold(shut, 10, 9, 3), FoldOpen { top: 0, bottom: 4 });
        assert_eq!(reveal_in_fold(FoldOpen { top: 0, bottom: 95 }, 100, 2, 3), FoldOpen { top: 5, bottom: 95 });
    }

    #[test]
    fn columns_count_tabs_and_wide_characters() {
        assert_eq!(display_columns("let x = 1;"), 10);
        assert_eq!(display_columns("\tx"), 5);
        assert_eq!(display_columns("ab\tx"), 5);
        assert_eq!(display_columns("日本"), 4);
        assert_eq!(display_columns("e\u{301}"), 1);
        assert_eq!(indent_columns("  \tfoo"), 4);
        assert_eq!(expand_tabs("a\tb\tc"), "a   b   c");
        assert_eq!(expand_tabs("plain"), "plain");
    }

    #[test]
    fn a_line_that_fits_is_one_row_and_is_not_scanned() {
        assert_eq!(wrap_rows(80, 80, || panic!("scanned a line that fits")), 1);
        assert!(wrap_breaks("short", 80).is_empty());
    }

    #[test]
    fn wrapped_rows_cover_the_line_within_the_columns() {
        let lines = [
            "    let message = format!(\"{} of {} files read and measured so far\", progress.read, progress.known);".to_owned(),
            "x".repeat(205),
            "\t\tsome(words, that, go, on); and_one_very_long_identifier_without_any_break_in_it_at_all_whatsoever();".to_owned(),
            "日本語のテキストは幅が二倍になるので折り返しの位置も変わります。そうです。".to_owned(),
        ];
        for line in &lines {
            for columns in [8, 20, 37, 80] {
                let breaks = wrap_breaks(line, columns);
                let hang = hanging_indent(line, columns);
                let mut starts = vec![0];
                starts.extend(&breaks);
                starts.push(line.len());
                assert!(starts.windows(2).all(|pair| pair[0] < pair[1]), "empty row in {breaks:?}");
                for (row, pair) in starts.windows(2).enumerate() {
                    let room = if row == 0 { columns } else { columns - hang };
                    // Tab stops count from the line's start.
                    let before = display_columns(&line[..pair[0]]);
                    let width = display_columns(&line[..pair[1]]) - before;
                    assert!(width <= room.max(2), "row {row} of {line:?} at {columns}: {width} > {room}");
                }
                assert_eq!(wrap_rows(display_columns(line), columns, || line), breaks.len() as u32 + 1);
            }
        }
    }

    #[test]
    fn a_row_breaks_after_a_space_when_one_is_near() {
        let line = "alpha beta gamma delta";
        let breaks = wrap_breaks(line, 12);
        assert_eq!(breaks, [11]);
        assert_eq!(&line[..11], "alpha beta ");
    }

    #[test]
    fn wrap_prefix_is_none_until_a_line_is_too_wide() {
        let old = "short\nlines\n";
        let new = format!("short\n{}\nlines\n", "word ".repeat(30));
        let diff = Diff::new(old, &new, &DiffOptions::default());
        let (old_widths, new_widths) = (line_widths(old, diff.old_lines()), line_widths(&new, diff.new_lines()));
        let old_side = SideLines { text: old, lines: diff.old_lines(), widths: &old_widths };
        let new_side = SideLines { text: &new, lines: diff.new_lines(), widths: &new_widths };
        assert_eq!(wrap_prefix(&diff, Mode::Unified, old_side, new_side, 200), None);
        let prefix = wrap_prefix(&diff, Mode::Unified, old_side, new_side, 50).unwrap();
        // 150 columns in rows of 50: the row before it is one row tall.
        assert_eq!(prefix, [0, 1, 4, 5]);
        assert_eq!(rows_height(&(0..3), Some(&prefix)), 5. * LINE);
        // The row at a height: inside the wrapped line is still that line.
        assert_eq!(row_in_span(&(0..3), 0., Some(&prefix)), (0, 0.));
        assert_eq!(row_in_span(&(0..3), LINE * 3.5, Some(&prefix)), (1, LINE));
        assert_eq!(row_in_span(&(0..3), LINE * 4., Some(&prefix)), (2, LINE * 4.));
        assert_eq!(row_in_span(&(0..3), 1e6, Some(&prefix)), (2, LINE * 4.));
        assert_eq!(row_in_span(&(5..9), LINE * 2.2, None), (7, LINE * 2.));
    }

    #[test]
    fn a_split_row_is_as_tall_as_its_taller_side() {
        let old = "a\nshort\nz\n";
        let new = format!("a\n{}\nz\n", "short ".repeat(20));
        let diff = Diff::new(old, &new, &DiffOptions::default());
        let (old_widths, new_widths) = (line_widths(old, diff.old_lines()), line_widths(&new, diff.new_lines()));
        let old_side = SideLines { text: old, lines: diff.old_lines(), widths: &old_widths };
        let new_side = SideLines { text: &new, lines: diff.new_lines(), widths: &new_widths };
        assert_eq!(diff.side_row_count(), 3);
        let prefix = wrap_prefix(&diff, Mode::Split, old_side, new_side, 40).unwrap();
        // 120 columns of six-column words in rows of 40: six words a row.
        assert_eq!(prefix, [0, 1, 5, 6]);
    }

    #[test]
    fn folds_hide_what_is_far_from_a_change_and_nothing_else() {
        let (old, new) = edited(100, &[10, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let (sheet, regions) = sheet(&diff, &new, Mode::Unified, &[], &[]);
        // Before the first change, between the two, after the second.
        assert_eq!(regions.len(), 3);
        assert_eq!(regions[0].new, 0..7);
        assert_eq!(regions[1].new, 14..57);
        assert_eq!(regions[2].new, 64..100);
        let kinds: Vec<_> = sheet.items.iter().map(|item| item.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                ItemKind::Header,
                ItemKind::Fold(0),
                ItemKind::Rows(7..15),
                ItemKind::Fold(1),
                ItemKind::Rows(58..66),
                ItemKind::Fold(2),
            ]
        );
        assert_eq!(covered(&sheet, &regions, &[], Mode::Unified), diff.row_count());
        assert_eq!(sheet.height, f64::from(HEADER_HEIGHT) + 3. * f64::from(FOLD_HEIGHT) + 16. * LINE);
        // A short unchanged stretch between two changes is simply shown.
        let (old, new) = edited(30, &[10, 16]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        assert_eq!(fold_regions(&diff, &new).len(), 2);
    }

    #[test]
    fn a_fold_opens_from_either_end_and_folds_again() {
        let (old, new) = edited(100, &[10, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let regions = fold_regions(&diff, &new);
        let len = regions[1].len();
        assert_eq!(len, 43);
        let mut open = vec![FoldOpen::default(); 3];

        open[1].open_down(10, len);
        let (partly, _) = sheet(&diff, &new, Mode::Unified, &open, &[]);
        let middle: Vec<_> = partly.items[2..5].iter().map(|item| item.kind.clone()).collect();
        assert_eq!(middle, [ItemKind::Rows(7..25), ItemKind::Fold(1), ItemKind::Rows(58..66)]);
        assert_eq!(open[1].hidden(len), 10..43);

        open[1].open_up(5, len);
        let (partly, regions) = sheet(&diff, &new, Mode::Unified, &open, &[]);
        assert_eq!(partly.items[4].kind, ItemKind::Rows(53..66));
        assert_eq!(covered(&partly, &regions, &open, Mode::Unified), diff.row_count());

        // Opening more than is left opens what is left; the fold row goes.
        open[1].open_down(1000, len);
        assert!(open[1].hidden(len).is_empty());
        let (whole, regions) = sheet(&diff, &new, Mode::Unified, &open, &[]);
        assert!(!whole.items.iter().any(|item| item.kind == ItemKind::Fold(1)));
        assert_eq!(covered(&whole, &regions, &open, Mode::Unified), diff.row_count());

        // Fold again: as at first.
        open[1] = FoldOpen::default();
        let (again, _) = sheet(&diff, &new, Mode::Unified, &open, &[]);
        let (first, _) = sheet(&diff, &new, Mode::Unified, &[], &[]);
        assert_eq!(again, first);

        let mut all = FoldOpen::default();
        all.open_all(len);
        assert!(all.hidden(len).is_empty());
    }

    #[test]
    fn split_and_unified_fold_the_same_lines() {
        let (old, new) = edited(100, &[10, 11, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let mut open = vec![FoldOpen::default(); 3];
        open[1].open_down(4, 43);
        for mode in [Mode::Unified, Mode::Split] {
            let (sheet, regions) = sheet(&diff, &new, mode, &open, &[]);
            let rows = match mode {
                Mode::Unified => diff.row_count(),
                Mode::Split => diff.side_row_count(),
            };
            assert_eq!(covered(&sheet, &regions, &open, mode), rows);
            for (index, region) in regions.iter().enumerate() {
                assert_eq!(region.rows.len(), region.side_rows.len());
                let hidden = open[index].hidden(region.len());
                let first = region.start(mode) + hidden.start;
                // The first hidden row is the same new line in both modes.
                let line = row_line(&diff, mode, Side::New, first).unwrap();
                assert_eq!(line, (Side::New, region.new.start + hidden.start));
            }
        }
    }

    /// The lines on each half of every split row.
    fn halves(diff: &Diff) -> Vec<(Option<usize>, Option<usize>)> {
        let line = |side: Side, row: usize| row_line(diff, Mode::Split, side, row).map(|(_, line)| line);
        (0..diff.side_row_count()).map(|row| (line(Side::Old, row), line(Side::New, row))).collect()
    }

    #[test]
    fn side_by_side_a_changed_line_faces_what_it_became_and_the_rest_faces_nothing() {
        let old = "fn spawn(settings: &Settings) {\n    let debounce = Duration::from_millis(150);\n    start(debounce);\n    old_only();\n}\n";
        let new = "fn spawn(settings: &Settings) {\n    let debounce = settings.gutter.debounce();\n    if settings.gutter.on_save_only {\n        return on_save();\n    }\n    start(debounce);\n}\n";
        let diff = Diff::new(old, new, &DiffOptions::default());
        assert_eq!(
            halves(&diff),
            [
                // Unchanged: the same line on both halves, each with its own number.
                (Some(0), Some(0)),
                // The rewritten line beside what it was rewritten to.
                (Some(1), Some(1)),
                // Added lines have nothing on the left.
                (None, Some(2)),
                (None, Some(3)),
                (None, Some(4)),
                (Some(2), Some(5)),
                // A removed line has nothing on the right.
                (Some(3), None),
                (Some(4), Some(6)),
            ]
        );
        // One column shows the same lines in nine rows: removed, then added.
        assert_eq!(diff.row_count(), 9);
        let unified: Vec<_> = (0..9).map(|row| unified_line(&diff, row)).collect();
        assert_eq!(unified[1..3], [(Side::Old, 1), (Side::New, 1)]);
        // Both halves are as tall as each other: a row a line, filler or not.
        let (sheet, _) = sheet(&diff, new, Mode::Split, &[], &[]);
        assert_eq!(sheet.height, f64::from(HEADER_HEIGHT) + 8. * LINE);
    }

    #[test]
    fn side_by_side_every_line_is_on_one_row_in_order() {
        // Rewrites, insertions and removals scattered through a long file.
        let old: String = (0..400).map(|line| format!("    let v{line} = value.wrapping_mul({}) + {line};\n", line % 13)).collect();
        let new: String = (0..400)
            .filter(|line| line % 37 != 5)
            .map(|line| match line % 29 {
                3 => format!("    let v{line} = value.saturating_mul({}) + {line};\n", line % 13),
                11 => format!("    let v{line} = value.wrapping_mul({}) + {line};\n    log::trace!(\"after {line}\");\n", line % 13),
                _ => format!("    let v{line} = value.wrapping_mul({}) + {line};\n", line % 13),
            })
            .collect();
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let rows = halves(&diff);
        // No row is empty on both halves, and each half reads top to bottom.
        assert!(rows.iter().all(|(old, new)| old.is_some() || new.is_some()));
        let on = |side: Side| -> Vec<usize> {
            rows.iter()
                .filter_map(|(old, new)| match side {
                    Side::Old => *old,
                    Side::New => *new,
                })
                .collect()
        };
        assert_eq!(on(Side::Old), (0..diff.old_lines().len()).collect::<Vec<_>>());
        assert_eq!(on(Side::New), (0..diff.new_lines().len()).collect::<Vec<_>>());
        for (row, (old_line, new_line)) in rows.iter().enumerate() {
            // A line is found again from its number.
            if let Some(line) = old_line {
                assert_eq!(diff.side_row_of(Side::Old, *line), row);
            }
            if let Some(line) = new_line {
                assert_eq!(diff.side_row_of(Side::New, *line), row);
            }
            // Two lines share a row when they are the same line or one became
            // the other; a rewritten line keeps its number's neighbours.
            if let (Some(old_line), Some(new_line)) = (old_line, new_line) {
                let (before, after) = (diff.old_lines().line(&old, *old_line), diff.new_lines().line(&new, *new_line));
                assert!(before == after || before.replace("wrapping", "saturating") == after, "{before:?} beside {after:?}");
            }
        }
        // Fewer rows than one column needs: a pair takes one row, not two.
        assert!(diff.side_row_count() < diff.row_count());
    }

    #[test]
    fn down_and_up_stop_at_the_end_of_a_block() {
        let text = "\n    /// Doc.\n    fn on_save() {\n        body();\n    }\n\n    fn other() {\n        more();\n    }\n}\n";
        let index = LineIndex::new(text);
        // Down from the top: through the closing brace of `on_save`.
        assert_eq!(step_down(text, &index, 0..10, FOLD_STEP), 5);
        // Up from `}` of `other`: back to its `fn` line.
        assert_eq!(step_up(text, &index, 0..9, FOLD_STEP), 3);
        // From inside a body: through the line that closes it.
        assert_eq!(step_down(text, &index, 3..10, FOLD_STEP), 2);
        // No block in sight: the most allowed, and never more than there is.
        let flat = numbered(40);
        let index = LineIndex::new(&flat);
        assert_eq!(step_down(&flat, &index, 0..40, FOLD_STEP), 10);
        assert_eq!(step_down(&flat, &index, 0..40, FOLD_STEP_LARGE), 40);
        assert_eq!(step_up(&flat, &index, 0..4, FOLD_STEP), 4);
    }

    #[test]
    fn a_fold_is_labelled_with_the_block_it_is_in() {
        let mut old = String::from("impl GutterWatcher {\n");
        for line in 0..30 {
            old.push_str(&format!("    fn f{line}() {{}}\n"));
        }
        old.push_str("}\n");
        let new = old.replace("fn f3()", "fn three()");
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let regions = fold_regions(&diff, &new);
        assert_eq!(regions.last().unwrap().label, None, "the run to the end of the file is in no block");
        let new = old.replace("fn f3()", "fn three()").replace("fn f25()", "fn twenty_five()");
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let regions = fold_regions(&diff, &new);
        // The run between the two changes is inside the impl.
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].label.as_deref(), Some("impl GutterWatcher"));
    }

    #[test]
    fn a_host_row_follows_its_line_and_counts_in_the_tops() {
        let (old, new) = edited(100, &[10, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        // After row 9 (shown), after row 30 (folded away), after row 65 (the span's last).
        let hosts = [
            HostRow { after: 9, key: 1, height: 120. },
            HostRow { after: 30, key: 2, height: 80. },
            HostRow { after: 65, key: 3, height: 40. },
        ];
        let (with, regions) = sheet(&diff, &new, Mode::Unified, &[], &hosts);
        let (without, _) = sheet(&diff, &new, Mode::Unified, &[], &[]);
        let kinds: Vec<_> = with.items.iter().map(|item| item.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                ItemKind::Header,
                ItemKind::Fold(0),
                ItemKind::Rows(7..10),
                ItemKind::Host(1),
                ItemKind::Rows(10..15),
                ItemKind::Fold(1),
                ItemKind::Rows(58..66),
                ItemKind::Host(3),
                ItemKind::Fold(2),
            ]
        );
        assert_eq!(with.height, without.height + 160.);
        assert_eq!(covered(&with, &regions, &[], Mode::Unified), diff.row_count());
        // Rows under the card moved down by its height; rows above did not.
        assert_eq!(with.row_top(9, None), without.row_top(9, None));
        assert_eq!(with.row_top(10, None).unwrap(), without.row_top(10, None).unwrap() + 120.);
        assert_eq!(with.row_top(30, None), None);
    }

    #[test]
    fn a_strip_stands_above_its_change_under_the_host_rows_of_the_line_before() {
        let (old, new) = edited(100, &[10, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let regions = fold_regions(&diff, &new);
        let hosts = [HostRow { after: 9, key: 1, height: 120. }];
        // The two changes start at rows 10 and 61; a strip at a folded row has no place.
        let input = SheetInput { mode: Mode::Unified, rows: diff.row_count(), regions: &regions, open: &[], wrapped: None, hosts: &hosts, strips: &[10, 30, 61] };
        let with = Sheet::of_rows(&input);
        let without = Sheet::of_rows(&SheetInput { strips: &[], ..input });
        let kinds: Vec<_> = with.items.iter().map(|item| item.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                ItemKind::Header,
                ItemKind::Fold(0),
                ItemKind::Rows(7..10),
                ItemKind::Host(1),
                ItemKind::Strip(10),
                ItemKind::Rows(10..15),
                ItemKind::Fold(1),
                ItemKind::Rows(58..61),
                ItemKind::Strip(61),
                ItemKind::Rows(61..66),
                ItemKind::Fold(2),
            ]
        );
        assert_eq!(with.height, without.height + 2. * f64::from(STRIP_HEIGHT));
        assert_eq!(covered(&with, &regions, &[], Mode::Unified), diff.row_count());
        assert_eq!(with.row_top(10, None).unwrap(), without.row_top(10, None).unwrap() + f64::from(STRIP_HEIGHT));
        assert_eq!(with.item_of_row(10), Some(5));
    }

    #[test]
    fn several_host_rows_after_one_row_all_show() {
        let (old, new) = edited(100, &[10, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        // Two threads end on row 9 (both sides of a split row, or two on one
        // line); one more after row 65, the span's last, and one folded away.
        let hosts = [
            HostRow { after: 9, key: 1, height: 120. },
            HostRow { after: 9, key: 2, height: 30. },
            HostRow { after: 30, key: 3, height: 80. },
            HostRow { after: 65, key: 4, height: 40. },
            HostRow { after: 65, key: 5, height: 40. },
        ];
        let (with, regions) = sheet(&diff, &new, Mode::Unified, &[], &hosts);
        let (without, _) = sheet(&diff, &new, Mode::Unified, &[], &[]);
        let kinds: Vec<_> = with.items.iter().map(|item| item.kind.clone()).collect();
        assert_eq!(
            kinds,
            [
                ItemKind::Header,
                ItemKind::Fold(0),
                ItemKind::Rows(7..10),
                ItemKind::Host(1),
                ItemKind::Host(2),
                ItemKind::Rows(10..15),
                ItemKind::Fold(1),
                ItemKind::Rows(58..66),
                ItemKind::Host(4),
                ItemKind::Host(5),
                ItemKind::Fold(2),
            ]
        );
        assert_eq!(with.height, without.height + 230.);
        assert_eq!(covered(&with, &regions, &[], Mode::Unified), diff.row_count());
        assert_eq!(with.row_top(10, None).unwrap(), without.row_top(10, None).unwrap() + 150.);
        // The second card on a line sits under the first: where a reveal
        // finds it. A folded one has no place.
        let (first, first_height) = with.host_item(1).unwrap();
        assert_eq!((first, first_height), (with.row_top(9, None).unwrap() + f64::from(LINE_HEIGHT), 120.));
        assert_eq!(with.host_item(2), Some((first + 120., 30.)));
        assert_eq!(with.host_item(3), None);
    }

    #[test]
    fn rows_are_found_by_offset_and_offsets_by_row() {
        let (old, new) = edited(100_000, &[10, 50_000, 99_990]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let regions = fold_regions(&diff, &new);
        let mut open = vec![FoldOpen::default(); regions.len()];
        for (open, region) in open.iter_mut().zip(&regions) {
            open.open_all(region.len());
        }
        let (sheet, _) = sheet(&diff, &new, Mode::Unified, &open, &[]);
        assert_eq!(sheet.items.len(), 2);
        assert_eq!(sheet.height, f64::from(HEADER_HEIGHT) + diff.row_count() as f64 * LINE);
        for row in [0, 1, 4_242, 50_001, diff.row_count() - 1] {
            let top = sheet.row_top(row, None).unwrap();
            let item = sheet.item_at(top + 1.);
            let ItemKind::Rows(rows) = &sheet.items[item].kind else { panic!("not rows") };
            assert_eq!(row_in_span(rows, top + 1. - sheet.items[item].top, None).0, row);
        }
        assert_eq!(sheet.item_at(0.), 0);
        assert_eq!(sheet.item_at(1e9), 1);
    }

    #[test]
    fn files_stack_with_exact_tops() {
        let stack = Stack::new([100., 36., 2_100_000., 50.]);
        assert_eq!(stack.len(), 4);
        assert_eq!(stack.total(), 2_100_186.);
        assert_eq!(stack.top(2), 136.);
        assert_eq!(stack.file_at(0.), Some(0));
        assert_eq!(stack.file_at(99.9), Some(0));
        assert_eq!(stack.file_at(100.), Some(1));
        assert_eq!(stack.file_at(2_100_135.5), Some(2));
        assert_eq!(stack.file_at(2_100_136.), Some(3));
        assert_eq!(stack.file_at(1e12), Some(3));
        assert_eq!(Stack::new([]).file_at(0.), None);
    }

    #[test]
    fn the_first_new_line_shown_passes_over_folds_and_removed_lines() {
        let (old, new) = edited(60, &[30]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let (sheet, regions) = sheet(&diff, &new, Mode::Unified, &[FoldOpen::default(); 2], &[]);
        assert_eq!(regions.len(), 2);
        let top = |row: usize| sheet.row_top(row, None).unwrap();
        // Under the header is a fold row: the first line shown is the one
        // after the lines it hides.
        let first = regions[0].rows.end;
        assert_eq!(first_new_line(&sheet, &diff, Mode::Unified, None, f64::from(HEADER_HEIGHT)), Some((first, top(first))));
        // In the middle of a row: that row's line.
        assert_eq!(first_new_line(&sheet, &diff, Mode::Unified, None, top(first + 1) + 5.), Some((first + 1, top(first + 1))));
        // On the removed line: the added line under it, which has the same number.
        assert_eq!(unified_line(&diff, 30), (Side::Old, 30));
        assert_eq!(first_new_line(&sheet, &diff, Mode::Unified, None, top(30)), Some((30, top(31))));
        // Side by side they share a row.
        let (split, _) = self::sheet(&diff, &new, Mode::Split, &[FoldOpen::default(); 2], &[]);
        assert_eq!(first_new_line(&split, &diff, Mode::Split, None, split.row_top(30, None).unwrap()), Some((30, split.row_top(30, None).unwrap())));
        // In the fold that ends the file there is none.
        assert_eq!(first_new_line(&sheet, &diff, Mode::Unified, None, sheet.height - 1.), None);
    }
}
