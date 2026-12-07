//! The diff surface: every file of a change set in one scroll, as rows.
//!
//! This is not the code editor. A file is a header and the rows of its
//! complete diff (`dove-diff`), with unchanged runs behind fold rows that
//! open in place; the surface lays the files end to end and draws only what
//! is on screen. Row heights are known without shaping anything (see
//! [`model`]), so the scrollbar, jumps and the overview ruler are exact
//! however long the change is.
//!
//! What is slow happens off the UI thread, once per file revision: reading
//! a file's two texts (the change set does that), diffing them, and
//! colouring each side from its own whole text ([`compute`]). Rows appear as
//! soon as the diff is in, in plain text, and take their colours without
//! moving.
//!
//! Because it is not the editor, the surface selects, copies and finds for
//! itself ([`interact`], [`find`], on the plain model in [`select`]), and
//! asks language servers about names by file position ([`lookup`]).
//!
//! The surface knows nothing about where a change came from: it reads a
//! [`ChangeSet`]. A host puts it in a pane: the Changes pane
//! (`panes::changes_view`) and the watch view's Diff (`panes::watch`);
//! the Changes view's page draws its own diff and borrows only the
//! syntax colours ([`compute`]). The work log's first rows of an edit
//! (`panes::agent::worklog`) open here with Show full. A host may
//! supply rows of its own after lines and marks in the lane (see
//! [`HostSlots`]); review threads arrive that way.

mod act;
pub(crate) mod compute;
mod edit;
mod find;
mod glyphs;
mod interact;
mod lookup;
mod model;
mod paint;
mod parts;
mod select;
mod tree;

use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_diff::{BlockId, Side};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::{
    actions::secondary,
    changes::{Act, ChangeFile, ChangeSet, ChangeSetEvent, FileId, FileKind, FileTexts, LoadState, SideText},
    motion,
    panes::language_for,
    theme::{ThemeId, tokens},
};
use compute::{FileData, Highlights};
use model::{
    Body, FoldOpen, HEADER_HEIGHT, HostRow, ItemKind, LINE_HEIGHT, Sheet, SheetInput, Stack, row_in_span, row_line, wrap_prefix,
};
pub use interact::Selection;
pub use lookup::Lookups;
pub use model::Mode;
pub(crate) use parts::{count_label, counts, icon_button, size_label, status_tile};
pub(crate) use tree::{Shown, TreeFile, TreeRow, row_of, shown, tree_rows};

/// The thread lane at the left of a row (and of each half in split).
pub(crate) const LANE: f32 = 26.;
/// One line-number column.
pub(crate) const NUMBER: f32 = 38.;
/// The compact gutter's one line-number column (a narrow host's, the watch
/// view's inspector): the new line's number, or a removed line's old one.
const NUMBER_COMPACT: f32 = 32.;
/// The column of the edge bar.
pub(crate) const EDGE: f32 = 14.;
/// Between the edge bar's column and the code.
pub(crate) const CODE_GAP: f32 = 4.;
/// The overview ruler and scrollbar at the right edge.
pub(crate) const RULER: f32 = 12.;
/// Clear space right of the code.
const CODE_PAD: f32 = 12.;
/// A one-line body: a binary file's sizes, a generated file's reason.
const NOTE_HEIGHT: f32 = 44.;
/// The placeholder rows of a file not read yet.
const SKELETON_HEIGHT: f32 = 4. * LINE_HEIGHT;
/// The "Reading the change" row above the first file.
const STATUS_HEIGHT: f32 = 36.;
/// Files read and diffed at a time.
const READS: usize = 4;
/// How long a wheel turn or a jump takes to arrive.
const WHEEL_EASE: Duration = Duration::from_millis(120);
const JUMP_EASE: Duration = Duration::from_millis(220);
/// Rows growing out of a fold row, a file body collapsing.
const FOLD_OPEN_EASE: Duration = Duration::from_millis(160);
const FOLD_CLOSE_EASE: Duration = Duration::from_millis(140);
const COLLAPSE_EASE: Duration = Duration::from_millis(180);
/// The tint on rows a fold just showed, after the pointer left them.
const FRESH_FADE: Duration = Duration::from_millis(600);
/// Sides whose syntax colours are kept, beyond the files on screen.
const COLOURED_FILES: usize = 48;
/// The rows of the other layout fading in.
const LAYOUT_FADE: Duration = Duration::from_millis(160);
/// A host's row opening: what is below it slides down.
const HOST_OPEN_EASE: Duration = Duration::from_millis(180);
/// Lines shown beyond a line a jump opened a fold for.
pub(crate) const REVEAL_CONTEXT: usize = 3;

/// What the surface tells its host.
#[derive(Clone, Debug, PartialEq)]
pub enum SurfaceEvent {
    /// Other files are on screen, or another one is at the top.
    InView,
    /// Viewed, collapsed, the layout or a toggle changed.
    State,
    /// Open this file in the editor, at a line when one is known (1-based).
    Open { path: PathBuf, line: u32, column: u32 },
    /// Select this file in the files block.
    Reveal(PathBuf),
    /// What is selected changed ([`DiffSurface::selection`]).
    Selection,
    /// Something to tell the user in a sentence: why a name could not be
    /// looked up.
    Notice(SharedString),
    /// The file being edited inside the diff was written to disk. `asked`:
    /// by Ctrl+S or by leaving edit mode, not by the write that follows the
    /// keys.
    Saved { path: PathBuf, asked: bool },
    /// Comment on these lines: they were picked in the lane (a press, or a
    /// drag down it), or Comment was asked for on a change or on the
    /// selected lines.
    Comment { file: FileId, side: Side, lines: Range<usize> },
    /// Ask the agent the host named ([`DiffSurface::set_asks`]) about these
    /// lines: Ask was pressed on the selected lines.
    Ask { file: FileId, side: Side, lines: Range<usize> },
}

/// What a host draws inside the surface. The surface makes the room and
/// keeps the scroll exact; the host owns what is in it.
#[derive(Clone)]
pub struct HostSlots {
    /// The rows that follow lines of a file, in any order.
    pub rows: Rc<dyn Fn(FileId, &App) -> Vec<HostLine>>,
    /// One of those rows. Its height is measured when it is first on screen
    /// and whenever the host says it changed.
    pub row: Rc<dyn Fn(u64, RowRoom, &mut Window, &mut App) -> AnyElement>,
    /// What goes in the lane beside a line ([`LANE`] wide, a row high).
    pub lane: Rc<dyn Fn(LaneCell, &mut Window, &mut App) -> Option<AnyElement>>,
    /// What a fold row says about the host's rows on the new lines it hides
    /// ("2 threads"), with the lane mark that stands for them.
    pub fold: Rc<dyn Fn(FileId, Range<usize>, &mut Window, &mut App) -> Option<(SharedString, AnyElement)>>,
    /// What a file's header carries for the host's rows of that file (the
    /// comment badge), whether or not the body is shown.
    pub header: Rc<dyn Fn(FileId, &mut Window, &mut App) -> Option<AnyElement>>,
}

/// The room a host's row has. The row spans both halves side by side; what
/// is in it goes by its line: right of the seam for a line of the new side,
/// left of it for a line of the old side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowRoom {
    pub width: Pixels,
    /// Side by side: where the new half starts.
    pub seam: Option<Pixels>,
    /// How far below its line the row starts: the height of the host rows
    /// that follow the same line before it.
    pub below: Pixels,
}

/// A row the host supplies after a line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostLine {
    pub side: Side,
    pub line: usize,
    /// The host's name for the row, unique in the surface.
    pub key: u64,
    /// Its height until it has been measured.
    pub height: f32,
}

/// A place in the lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneCell {
    pub file: FileId,
    pub side: Side,
    pub line: usize,
    pub hovered: bool,
}

/// What a file shows under its header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BodyKind {
    /// Collapsed or viewed: the header only.
    Closed,
    Rows,
    /// Not read yet.
    Skeleton,
    Binary,
    Image,
    /// Collapsed at first because a tool writes the file.
    Generated,
    /// Reading it failed.
    Failed,
    /// One side is not text, or was not recorded.
    Opaque,
    /// Text with no lines on either side.
    Empty,
    /// The code editor on the file, while it is edited in place.
    Editing,
}

/// A decision about one changed block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    Kept,
}

/// What the surface holds about one file of the change set.
pub(crate) struct FileState {
    pub id: FileId,
    /// Names the file's elements; never reused.
    pub serial: u64,
    pub collapsed: bool,
    pub viewed: bool,
    /// A generated file's diff was asked for.
    pub show_generated: bool,
    /// Its rows are wanted and no read is running for them.
    want: bool,
    reading: bool,
    pub failed: Option<SharedString>,
    /// Why there are no rows though the file was read.
    pub opaque: Option<SharedString>,
    pub data: Option<Arc<FileData>>,
    /// Whether `data` was diffed with whitespace hidden.
    data_hides: bool,
    /// Syntax colours of the old and the new text of `data`.
    pub colors: Option<Arc<[Highlights; 2]>>,
    coloring: bool,
    pub open: Vec<FoldOpen>,
    pub wrapped: Option<Vec<u32>>,
    pub sheet: Sheet,
    pub body: BodyKind,
    /// Bumps when its rows look different: shaped lines are remade.
    pub epoch: u64,
    pub marks: HashMap<BlockId, Mark>,
    /// Both versions of a picture, for the file revision they were read at.
    pub pictures: Option<(u64, parts::Pictures)>,
    pub picturing: bool,
    pub picture_mode: parts::PictureMode,
    /// Where the pointer is across a swiped or blended picture (0 to 1).
    pub picture_at: f32,
    /// What the search found in it, in row order; `None` while it has not
    /// been searched.
    pub found: Option<Arc<Vec<select::Match>>>,
    /// The frame it was last on screen in.
    seen: u64,
}

impl FileState {
    fn new(id: FileId, serial: u64) -> Self {
        Self {
            id,
            serial,
            collapsed: false,
            viewed: false,
            show_generated: false,
            want: false,
            reading: false,
            failed: None,
            opaque: None,
            data: None,
            data_hides: false,
            colors: None,
            coloring: false,
            open: Vec::new(),
            wrapped: None,
            sheet: Sheet::header_only(),
            body: BodyKind::Skeleton,
            epoch: 0,
            marks: HashMap::new(),
            pictures: None,
            picturing: false,
            picture_mode: parts::PictureMode::default(),
            picture_at: 0.5,
            found: None,
            seen: 0,
        }
    }

    /// Rows in the mode's numbering.
    pub fn rows(&self, mode: Mode) -> usize {
        self.data.as_ref().map_or(0, |data| match mode {
            Mode::Unified => data.diff.row_count(),
            Mode::Split => data.diff.side_row_count(),
        })
    }
}

/// Where the code sits in the viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Geometry {
    pub width: f32,
    pub height: f32,
    pub mode: Mode,
    /// The width of one cell: the whole row in unified, a half in split.
    pub cell: f32,
    /// Where the code starts within a cell.
    pub code: f32,
    /// The width of the line-number columns before the edge bar.
    pub numbers: f32,
    /// One line-number column in unified (see [`DiffSurface::set_compact`]).
    pub compact: bool,
    /// The advance of one column of the code font.
    pub advance: f32,
    /// Columns of code a cell has room for.
    pub columns: u32,
}

impl Geometry {
    fn new(width: f32, height: f32, mode: Mode, advance: f32, compact: bool) -> Self {
        let content = (width - RULER).max(0.);
        let compact = compact && mode == Mode::Unified;
        let (cell, numbers) = match mode {
            Mode::Unified if compact => (content, NUMBER_COMPACT),
            Mode::Unified => (content, 2. * NUMBER),
            Mode::Split => (((content - 1.) / 2.).floor().max(0.), NUMBER),
        };
        let code = LANE + numbers + EDGE + CODE_GAP;
        let columns = if advance > 0. { ((cell - code - CODE_PAD) / advance).floor().max(1.) as u32 } else { 80 };
        Self { width, height, mode, cell, code, numbers, compact, advance, columns }
    }

    /// The left edge of the cell of `side` (in unified there is one cell).
    pub fn cell_x(&self, side: Side) -> f32 {
        match (self.mode, side) {
            (Mode::Split, Side::New) => self.cell + 1.,
            _ => 0.,
        }
    }

    /// The width of the cell of `side`.
    pub fn cell_width(&self, side: Side) -> f32 {
        match (self.mode, side) {
            (Mode::Split, Side::New) => (self.width - RULER - self.cell - 1.).max(0.),
            _ => self.cell,
        }
    }

    /// The half a point `x` across the rows is in, side by side.
    pub fn side_at(&self, x: f32) -> Option<Side> {
        (self.mode == Mode::Split).then(|| if x >= self.cell_x(Side::New) { Side::New } else { Side::Old })
    }

    /// The room the code has in a cell.
    pub fn code_width(&self) -> f32 {
        (self.cell - self.code).max(0.)
    }
}

/// The scroll offset, eased toward a target.
#[derive(Clone, Copy, Debug)]
struct Scroll {
    top: f64,
    from: f64,
    target: f64,
    started: Option<(Instant, Duration)>,
}

impl Scroll {
    fn new() -> Self {
        Self { top: 0., from: 0., target: 0., started: None }
    }

    fn jump(&mut self, top: f64) {
        *self = Self { top, from: top, target: top, started: None };
    }

    fn glide(&mut self, target: f64, duration: Duration) {
        if duration.is_zero() {
            self.jump(target);
            return;
        }
        self.from = self.top;
        self.target = target;
        self.started = Some((Instant::now(), duration));
    }

    /// Move everything by `delta` (the content above grew or shrank).
    fn shift(&mut self, delta: f64) {
        self.top += delta;
        self.from += delta;
        self.target += delta;
    }

    /// Step the glide; whether it is still under way.
    fn step(&mut self) -> bool {
        let Some((started, duration)) = self.started else {
            return false;
        };
        let t = (started.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.);
        self.top = self.from + (self.target - self.from) * (1. - (1. - t).powi(3));
        if t >= 1. {
            self.jump(self.target);
            return false;
        }
        true
    }

    fn clamp(&mut self, max: f64) {
        let max = max.max(0.);
        if self.target > max || self.target < 0. {
            self.target = self.target.clamp(0., max);
        }
        if self.top > max || self.top < 0. {
            self.top = self.top.clamp(0., max);
            self.from = self.from.clamp(0., max);
        }
    }
}

/// Rows below a place sliding to where they now belong, after rows opened
/// or closed above them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Slide {
    /// Everything at or below this offset of the content moves.
    pub at: f64,
    /// How far it started from where it belongs.
    pub by: f32,
    started: Instant,
    duration: Duration,
}

impl Slide {
    /// How far the moving part still is from where it belongs.
    pub fn offset(&self) -> f32 {
        let t = (self.started.elapsed().as_secs_f32() / self.duration.as_secs_f32()).min(1.);
        self.by * (1. - t).powi(3)
    }

    fn done(&self) -> bool {
        self.started.elapsed() >= self.duration
    }
}

/// The rows a fold just showed, tinted until the pointer has been on them
/// and left.
#[derive(Clone, Debug)]
pub(crate) struct Fresh {
    pub file: FileId,
    pub region: usize,
    entered: bool,
    left: Option<Instant>,
}

impl Fresh {
    /// How strong the tint is now (1 down to 0).
    pub fn strength(&self) -> f32 {
        match self.left {
            Some(left) => 1. - (left.elapsed().as_secs_f32() / FRESH_FADE.as_secs_f32()).min(1.),
            None => 1.,
        }
    }
}

/// The place the top of the viewport shows, to keep it there while the
/// content above changes height.
struct Anchor {
    file: FileId,
    line: Option<(Side, usize)>,
    /// From the top of that line (or of the file, without a line).
    offset: f64,
}

/// What a read of a file came back with.
enum Loaded {
    Data(FileData, bool),
    Opaque(SharedString),
}

pub struct DiffSurface {
    set: Entity<ChangeSet>,
    focus: FocusHandle,
    pub(crate) files: Vec<FileState>,
    places: HashMap<FileId, usize>,
    pub(crate) stack: Stack,
    /// The status row above the first file, when the change is arriving.
    pub(crate) lead: f32,
    pub(crate) mode: Mode,
    pub(crate) wrap: bool,
    hide_whitespace: bool,
    /// One line-number column (unified only), for a narrow host.
    compact: bool,
    all_open: bool,
    pub(crate) geometry: Geometry,
    scroll: Scroll,
    pub(crate) scroll_x: f32,
    wanted: VecDeque<FileId>,
    running: usize,
    pub(crate) shapes: paint::Shapes,
    /// Bumps when every shaped line is stale (wrap, width, theme).
    pub(crate) shape_epoch: u64,
    pub(crate) frame: u64,
    /// Bumps when any file's height or marks changed (the ruler is redrawn).
    pub(crate) stack_epoch: u64,
    serials: u64,
    pub(crate) slide: Option<Slide>,
    pub(crate) fresh: Option<Fresh>,
    in_view: Range<usize>,
    top_file: Option<FileId>,
    /// Files that changed below the viewport since it was last at them.
    pub(crate) news: usize,
    news_at: Option<FileId>,
    opened: Instant,
    first_rows: bool,
    theme: ThemeId,
    pub(crate) thumb_drag: Option<f32>,
    /// The row the pointer is on, and in split the half it is in, kept
    /// while a host draws in the lane.
    pub(crate) hovered: Option<(FileId, usize, Option<Side>)>,
    pub(crate) ruler_cache: Option<(u64, f32, Rc<Vec<paint::RulerMark>>)>,
    pub(crate) host: Option<HostSlots>,
    pub(crate) host_heights: HashMap<u64, f32>,
    /// Lines the host is commenting on: their lane and numbers are tinted
    /// as picked lines are.
    pub(crate) commenting: Option<(FileId, Side, Range<usize>)>,
    /// Who a line selection's bar offers to ask about its lines ("Flock"):
    /// the agent whose change the host shows.
    pub(crate) asks: Option<SharedString>,
    /// A line to bring on screen once its file's rows are read, and the
    /// host's row under it that must show too.
    reveal: Option<(FileId, Side, usize, Option<u64>)>,
    /// A host row to keep whole in view ([`Self::show_host_row`]) while
    /// the rows around it are measured, and whether a frame has been drawn
    /// since: the rows above it may be far taller than their estimates.
    show_host: Option<(FileId, u64, bool)>,
    /// What the host offers under "No changes": a way to compare something
    /// else.
    pub(crate) empty_slot: Option<Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>>,
    /// A host row turned out another height than the sheet gave it.
    host_stale: bool,
    /// Where the rows are in the window.
    pub(crate) origin: Point<Pixels>,
    /// The rows last drawn: what the pointer is on is found in them.
    pub(crate) shown: Rc<Vec<paint::RowPaint>>,
    /// The pointer, in the viewport, while it is over the rows or dragging.
    pub(crate) pointer: Option<Point<Pixels>>,
    pub(crate) selection: Option<Selection>,
    drag: Option<interact::Drag>,
    /// The change J and K last went to.
    pub(crate) current: Option<(FileId, BlockId)>,
    /// The change the pointer is on.
    pub(crate) hover_block: Option<(FileId, BlockId)>,
    /// Whether the pointer went to a change after J and K last did: the
    /// keys then act on the pointer's change.
    pub(crate) pointer_leads: bool,
    /// Where the change bars of the last frame are, in the viewport.
    pub(crate) bar_rects: Vec<Bounds<Pixels>>,
    /// What the line selection holds to act on, for the selection it was
    /// worked out for.
    pub(crate) picked: Option<(act::PickedKey, Rc<act::Picked>)>,
    /// Counts the switches between unified and split: each fades in.
    layouts: u64,
    pub(crate) find: Option<find::Find>,
    pub(crate) lookup: lookup::Lookup,
    /// The file whose rows are the editor right now.
    pub(crate) editing: Option<edit::Editing>,
    /// The file to edit is being read from disk first.
    edit_opening: Option<Task<()>>,
    /// The file to edit once the one being edited has closed.
    edit_next: Option<FileId>,
    /// The file whose text this surface wrote when its editor closed: the
    /// change the set reports for it next is not somebody else's.
    own_write: Option<FileId>,
    /// The editor's focus, while the editor is drawn and has the keys.
    editor_keys: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SurfaceEvent> for DiffSurface {}

impl Focusable for DiffSurface {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DiffSurface {
    pub fn new(set: Entity<ChangeSet>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.subscribe(&set, Self::on_change),
            cx.observe(&set, |_, _, cx| cx.notify()),
            cx.on_release(|this, cx| this.write_edit_on_release(cx)),
        ];
        let mut this = Self {
            set,
            focus: cx.focus_handle(),
            files: Vec::new(),
            places: HashMap::new(),
            stack: Stack::default(),
            lead: 0.,
            mode: Mode::Unified,
            wrap: false,
            hide_whitespace: false,
            compact: false,
            all_open: false,
            geometry: Geometry::new(0., 0., Mode::Unified, 0., false),
            scroll: Scroll::new(),
            scroll_x: 0.,
            wanted: VecDeque::new(),
            running: 0,
            shapes: paint::Shapes::default(),
            shape_epoch: 0,
            frame: 0,
            stack_epoch: 0,
            serials: 0,
            slide: None,
            fresh: None,
            in_view: 0..0,
            top_file: None,
            news: 0,
            news_at: None,
            opened: Instant::now(),
            first_rows: false,
            theme: tokens(cx).id,
            thumb_drag: None,
            hovered: None,
            ruler_cache: None,
            host: None,
            host_heights: HashMap::new(),
            commenting: None,
            asks: None,
            reveal: None,
            show_host: None,
            empty_slot: None,
            host_stale: false,
            origin: Point::default(),
            shown: Rc::default(),
            pointer: None,
            selection: None,
            drag: None,
            current: None,
            hover_block: None,
            pointer_leads: false,
            bar_rects: Vec::new(),
            picked: None,
            layouts: 0,
            find: None,
            lookup: lookup::Lookup::default(),
            editing: None,
            edit_opening: None,
            edit_next: None,
            own_write: None,
            editor_keys: None,
            _subscriptions: subscriptions,
        };
        this.sync_files(&[], cx);
        this
    }

    pub fn change_set(&self) -> &Entity<ChangeSet> {
        &self.set
    }

    pub(crate) fn state(&self, id: FileId) -> Option<&FileState> {
        self.places.get(&id).map(|&place| &self.files[place])
    }
}

/// What a host reads and sets.
impl DiffSurface {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// How wide the rows' viewport was when it was last drawn.
    pub fn width(&self) -> f32 {
        self.geometry.width
    }

    pub fn wraps(&self) -> bool {
        self.wrap
    }

    pub fn hides_whitespace(&self) -> bool {
        self.hide_whitespace
    }

    /// Whether every fold of every file is open.
    pub fn all_open(&self) -> bool {
        self.all_open
    }

    /// The same as places in the change set's list of files: the one at
    /// the top of the scroll, and the run with rows on screen.
    pub fn in_view_places(&self) -> (Option<usize>, Range<usize>) {
        (self.top_file.and_then(|id| self.place(id)), self.in_view.start.min(self.files.len())..self.in_view.end.min(self.files.len()))
    }

    pub fn is_viewed(&self, id: FileId) -> bool {
        self.state(id).is_some_and(|state| state.viewed)
    }

    pub fn viewed_count(&self) -> usize {
        self.files.iter().filter(|state| state.viewed).count()
    }

    /// How many changes were kept, and how many there are in the files read.
    pub fn kept_counts(&self) -> (usize, usize) {
        self.files.iter().fold((0, 0), |(kept, all), state| {
            let blocks = state.data.as_ref().map_or(0, |data| data.diff.blocks().len());
            (kept + state.marks.len().min(blocks), all + blocks)
        })
    }

    /// Put the host's control under the "No changes" notice: the surface
    /// does not know what else there is to compare, its host does.
    pub fn set_empty_slot(&mut self, slot: Option<Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>>) {
        self.empty_slot = slot;
    }

    /// Offer to ask the agent called `name` about selected lines (`None`:
    /// no such offer). The host hears [`SurfaceEvent::Ask`].
    pub fn set_asks(&mut self, name: Option<SharedString>, cx: &mut Context<Self>) {
        if self.asks != name {
            self.asks = name;
            cx.notify();
        }
    }

    /// Ask about the selected lines, when the host offers that.
    pub(crate) fn ask_about_selection(&mut self, cx: &mut Context<Self>) {
        if self.asks.is_none() {
            return cx.propagate();
        }
        if let Some((file, side, lines)) = self.picked_lines() {
            self.set_selection(None, cx);
            cx.emit(SurfaceEvent::Ask { file, side, lines });
        }
    }

    /// Put the host's rows and lane marks in the surface.
    pub fn set_host(&mut self, host: Option<HostSlots>, cx: &mut Context<Self>) {
        self.host = host;
        self.host_changed(None, cx);
    }

    /// The host's rows of `file` (or of every file) changed, or one of them
    /// may have another height now.
    pub fn host_changed(&mut self, file: Option<FileId>, cx: &mut Context<Self>) {
        self.host_heights.clear();
        self.anchored(|this| match file.and_then(|id| this.places.get(&id).copied()) {
            Some(place) => this.lay_out(place, cx),
            None => (0..this.files.len()).for_each(|place| this.lay_out(place, cx)),
        });
        cx.notify();
    }

    /// The host row `key` of file `id` just appeared: what is below it
    /// slides down to make room instead of jumping.
    pub fn host_opened(&mut self, id: FileId, key: u64, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        let found = self.files[place].sheet.items.iter().find(|item| item.kind == ItemKind::Host(key)).map(|item| (item.top, item.height));
        if let Some((top, height)) = found {
            self.slide_from(self.file_top(place) + top, height as f32, HOST_OPEN_EASE, cx);
            cx.notify();
        }
    }

    /// Scroll as little as it takes to show the host row `key` of file `id`
    /// whole, below the sticky file header (its top, when it is taller than
    /// the view): a composer opened under a tall card is typed in on screen.
    /// It is kept in view until a frame measures no host row anew, as the
    /// heights of the rows above it come in.
    pub fn show_host_row(&mut self, id: FileId, key: u64, cx: &mut Context<Self>) {
        self.show_host = Some((id, key, false));
        self.keep_host_shown(cx);
    }

    fn keep_host_shown(&mut self, cx: &mut Context<Self>) {
        let Some((id, key, _)) = self.show_host else {
            return;
        };
        let Some(place) = self.place(id) else {
            self.show_host = None;
            return;
        };
        let Some((top, height)) = self.files[place].sheet.host_item(key) else {
            return;
        };
        let (margin, header) = (f64::from(LINE_HEIGHT), f64::from(HEADER_HEIGHT));
        let (top, bottom) = (self.file_top(place) + top, self.file_top(place) + top + height);
        let (scroll, view) = (self.scroll.target, f64::from(self.geometry.height));
        let highest = top - header - margin;
        let target = if bottom + margin > scroll + view {
            (bottom + margin - view).min(highest)
        } else if highest < scroll {
            highest
        } else {
            return;
        };
        self.scroll_to(target, true, cx);
    }

    /// Tint the lane and numbers of `lines` of `side` of a file as picked
    /// lines are: the lines a comment is being written on.
    pub fn set_commenting(&mut self, commenting: Option<(FileId, Side, Range<usize>)>, cx: &mut Context<Self>) {
        if self.commenting != commenting {
            self.commenting = commenting;
            cx.notify();
        }
    }

    /// The lines a line selection holds in its first file, on one side: the
    /// new side's when it holds any, else the old side's.
    pub fn picked_lines(&self) -> Option<(FileId, Side, Range<usize>)> {
        let span = self.span().filter(|span| span.lines)?;
        let place = span.start.place;
        let state = &self.files[place];
        let data = state.data.as_ref()?;
        let end = if span.end.place == place { span.end.row + 1 } else { state.rows(self.mode) };
        let part = act::rows_part(data, self.mode, span.side, &(span.start.row..end));
        if !part.new.is_empty() {
            Some((state.id, Side::New, part.new))
        } else if !part.old.is_empty() {
            Some((state.id, Side::Old, part.old))
        } else {
            None
        }
    }

    /// Bring `line` of `side` of file `id` on screen, a third of the way
    /// down, with the host's row under it: a collapsed or viewed file opens
    /// (and is read first when it was never read), and a fold that hides
    /// the line opens from its nearer end just far enough to show the line
    /// with [`REVEAL_CONTEXT`] lines beyond it. Whether the file is in the
    /// change.
    pub fn reveal_line(&mut self, id: FileId, side: Side, line: usize, cx: &mut Context<Self>) -> bool {
        self.reveal_at(id, side, line, None, cx)
    }

    /// [`Self::reveal_line`], and the host's row `key` among those under
    /// the line on screen as well: a row below others on the same line
    /// scrolls up as far as it needs to, keeping its top in view.
    pub fn reveal_host_row(&mut self, id: FileId, side: Side, line: usize, key: u64, cx: &mut Context<Self>) -> bool {
        self.reveal_at(id, side, line, Some(key), cx)
    }

    fn reveal_at(&mut self, id: FileId, side: Side, line: usize, key: Option<u64>, cx: &mut Context<Self>) -> bool {
        let Some(place) = self.place(id) else {
            return false;
        };
        let state = &mut self.files[place];
        if state.collapsed || state.viewed {
            state.collapsed = false;
            state.viewed = false;
            self.body_changed(place, cx);
        }
        self.reveal = Some((id, side, line, key));
        self.finish_reveal(cx);
        true
    }

    /// Carry out the reveal asked for, once the file's rows are there.
    fn finish_reveal(&mut self, cx: &mut Context<Self>) {
        let Some((id, side, line, key)) = self.reveal else {
            return;
        };
        let Some(place) = self.place(id) else {
            self.reveal = None;
            return;
        };
        let height = f64::from(self.geometry.height);
        let state = &self.files[place];
        if state.body == BodyKind::Editing {
            let top = self.file_top(place) + f64::from(HEADER_HEIGHT) + line as f64 * f64::from(LINE_HEIGHT);
            self.reveal = None;
            self.scroll_to(top - height / 3., true, cx);
            return;
        }
        let Some(data) = state.data.clone() else {
            // Not read yet: `loaded` comes back here.
            return;
        };
        if state.body != BodyKind::Rows {
            self.reveal = None;
            return;
        }
        let line = line.min(data.diff.lines(side).len().saturating_sub(1));
        let row = self.row_of(&data, side, line);
        if state.sheet.row_top(row, state.wrapped.as_deref()).is_none() {
            let mode = self.mode;
            let folded = data.regions.iter().enumerate().find(|(_, region)| (region.start(mode)..region.start(mode) + region.len()).contains(&row));
            if let Some((index, region)) = folded {
                let open = state.open.get(index).copied().unwrap_or_default();
                let opened = model::reveal_in_fold(open, region.len(), row - region.start(mode), REVEAL_CONTEXT);
                self.set_fold(place, index, opened, cx);
            }
        }
        self.reveal = None;
        let state = &self.files[place];
        if let Some(top) = state.sheet.row_top(row, state.wrapped.as_deref()) {
            let file_top = self.file_top(place);
            let mut target = file_top + top - height / 3.;
            // The host's row below the line: its bottom in view, or its top
            // when it is taller than the view.
            if let Some((host_top, host_height)) = key.and_then(|key| state.sheet.host_item(key)) {
                let margin = f64::from(LINE_HEIGHT);
                target = target.max(file_top + host_top + host_height + margin - height).min(file_top + host_top - margin);
            }
            self.scroll_to(target, true, cx);
        }
    }

    /// Lay the two sides out the other way. The line under the pointer
    /// stays where it is, else the line at the top does; folds stay as they
    /// are.
    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        let held = self.line_under_pointer();
        self.anchored(|this| {
            this.mode = mode;
            this.geometry = Geometry::new(this.geometry.width, this.geometry.height, mode, this.geometry.advance, this.compact);
            this.shape_epoch += 1;
            (0..this.files.len()).for_each(|place| this.lay_out(place, cx));
        });
        if let Some((caret, y)) = held
            && let Some(now) = self.caret_y(&caret)
        {
            self.scroll.shift(f64::from(now - y));
            let max = self.max_scroll();
            self.scroll.clamp(max);
        }
        // A surface that was never drawn has nothing to fade from.
        if self.frame > 0 {
            self.layouts += 1;
        }
        // Side by side a selection is of one side.
        if mode == Mode::Split && self.selection.is_some_and(|selection| selection.anchor.side != selection.head.side) {
            self.set_selection(None, cx);
        }
        self.close_card(cx);
        self.slide = None;
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }
}

impl DiffSurface {
    /// Host rows were laid out at another height than their sheets gave
    /// them: the next frame lays the sheets out again.
    pub(crate) fn host_measured(&mut self, measured: Vec<(u64, f32)>) {
        self.host_heights.extend(measured);
        self.host_stale = true;
    }

    pub(crate) fn place(&self, id: FileId) -> Option<usize> {
        self.places.get(&id).copied()
    }

    /// The offset of the top of file `place` in the content.
    pub(crate) fn file_top(&self, place: usize) -> f64 {
        f64::from(self.lead) + self.stack.top(place)
    }

    pub(crate) fn content_height(&self) -> f64 {
        f64::from(self.lead) + self.stack.total()
    }

    pub(crate) fn scroll_top(&self) -> f64 {
        self.scroll.top
    }

    fn max_scroll(&self) -> f64 {
        (self.content_height() - f64::from(self.geometry.height)).max(0.)
    }

    fn on_change(&mut self, _: Entity<ChangeSet>, event: &ChangeSetEvent, cx: &mut Context<Self>) {
        match event {
            ChangeSetEvent::Files { changed, .. } => self.sync_files(changed, cx),
            ChangeSetEvent::Facts(ids) => {
                // A file may have turned out binary, an image or generated.
                let ids = ids.clone();
                self.anchored(|this| {
                    for id in ids {
                        if let Some(place) = this.place(id) {
                            this.lay_out(place, cx);
                        }
                    }
                    this.sync_lead(cx);
                });
                self.pump(cx);
            }
            ChangeSetEvent::Described => self.anchored(|this| this.sync_lead(cx)),
            ChangeSetEvent::Texts(_) => {}
        }
        cx.notify();
    }

    /// Make `files` the change set's files, keeping what is known about the
    /// ones that stay. `changed` have new content: their rows stay until the
    /// new ones are read.
    fn sync_files(&mut self, changed: &[FileId], cx: &mut Context<Self>) {
        let ids: Vec<FileId> = self.set.read(cx).files().iter().map(|file| file.id).collect();
        let viewport_end = self.scroll.top + f64::from(self.geometry.height);
        // What this surface wrote itself is neither to be looked at again
        // nor news.
        let own = edit::own_change(&mut self.own_write, changed);
        self.anchored(|this| {
            let mut before: HashMap<FileId, FileState> = std::mem::take(&mut this.files).into_iter().map(|state| (state.id, state)).collect();
            for id in ids {
                let state = before.remove(&id).unwrap_or_else(|| {
                    this.serials += 1;
                    FileState::new(id, this.serials)
                });
                this.files.push(state);
            }
            this.places = this.files.iter().enumerate().map(|(place, state)| (state.id, place)).collect();
            this.lookup.keep_files(|id| this.places.contains_key(&id));
            for &id in changed {
                if let Some(place) = this.place(id) {
                    // A viewed file that changes again is to be looked at again.
                    if Some(id) != own {
                        this.files[place].viewed = false;
                    }
                    this.files[place].failed = None;
                    this.files[place].opaque = None;
                }
            }
            for place in 0..this.files.len() {
                this.lay_out(place, cx);
            }
            this.sync_lead(cx);
        });
        // What changed under the viewport is announced, not scrolled to.
        if self.first_rows {
            for &id in changed {
                if let Some(place) = self.place(id)
                    && Some(id) != own
                    && self.file_top(place) >= viewport_end
                {
                    self.news += 1;
                    self.news_at.get_or_insert(id);
                }
            }
        }
        self.drop_editing_if_gone(cx);
        // An agent may have edited the file being edited here.
        if self.editing_file().is_some_and(|id| changed.contains(&id)) {
            self.check_edited_file(cx);
        }
        self.pump(cx);
        cx.emit(SurfaceEvent::State);
    }

    /// Show the status row while the change is still being read.
    fn sync_lead(&mut self, cx: &App) {
        let set = self.set.read(cx);
        let progress = set.progress();
        let arriving = matches!(set.state(), LoadState::Loading) || progress.read < progress.known;
        // Before any file is listed the middle of the pane says so instead.
        self.lead = if arriving && !self.files.is_empty() { STATUS_HEIGHT } else { 0. };
    }

    /// What `state` shows under its header.
    fn body_of(state: &FileState, file: &ChangeFile) -> BodyKind {
        if state.collapsed || state.viewed {
            return BodyKind::Closed;
        }
        match file.kind {
            FileKind::Image { .. } => BodyKind::Image,
            FileKind::Binary { .. } => BodyKind::Binary,
            FileKind::Text if file.generated.is_some() && !state.show_generated => BodyKind::Generated,
            FileKind::Text if state.failed.is_some() => BodyKind::Failed,
            FileKind::Text if state.opaque.is_some() => BodyKind::Opaque,
            FileKind::Text => match &state.data {
                Some(data) if data.diff.row_count() == 0 => BodyKind::Empty,
                Some(_) => BodyKind::Rows,
                None => BodyKind::Skeleton,
            },
        }
    }

    /// Rebuild the sheet of file `place` from what is known about it, and
    /// ask for its rows when they are wanted and missing. The caller
    /// restacks (see [`Self::anchored`]).
    fn lay_out(&mut self, place: usize, cx: &App) {
        let (mode, wrap, columns, hide, all_open) = (self.mode, self.wrap, self.geometry.columns, self.hide_whitespace, self.all_open);
        let id = self.files[place].id;
        let Some(file) = self.set.read(cx).file(id) else {
            return;
        };
        let hosts = self.host.as_ref().map(|host| (host.rows)(id, cx)).unwrap_or_default();
        let strips = self.has_strips(cx);
        let edited = self.editing.as_ref().filter(|editing| editing.file == id).map(|editing| editing.lines);
        let state = &mut self.files[place];
        let body = match Self::body_of(state, file) {
            // The editor stands in for the rows of the file being edited.
            BodyKind::Rows | BodyKind::Skeleton | BodyKind::Empty if edited.is_some() => BodyKind::Editing,
            body => body,
        };
        state.body = body;
        let shows_rows = matches!(body, BodyKind::Rows | BodyKind::Skeleton | BodyKind::Empty);
        let stale = state.data.as_ref().is_none_or(|data| data.revision != file.revision) || state.data_hides != hide;
        if shows_rows && stale && !state.reading && !state.want {
            state.want = true;
            self.wanted.push_back(id);
        }
        state.sheet = match (body, &state.data) {
            (BodyKind::Closed, _) => Sheet::header_only(),
            (BodyKind::Editing, _) => Sheet::with_body(Body::Editor, edit::Editing::height(edited.unwrap_or(1))),
            (BodyKind::Rows, Some(data)) => {
                if state.open.len() != data.regions.len() {
                    state.open = vec![FoldOpen::default(); data.regions.len()];
                    if all_open {
                        for (open, region) in state.open.iter_mut().zip(&data.regions) {
                            open.open_all(region.len());
                        }
                    }
                }
                state.wrapped = if wrap { wrap_prefix(&data.diff, mode, data.side(Side::Old), data.side(Side::New), columns) } else { None };
                let mut host_rows: Vec<HostRow> = hosts
                    .iter()
                    .filter(|host| host.line < data.diff.lines(host.side).len())
                    .map(|host| HostRow {
                        after: match mode {
                            Mode::Unified => data.diff.row_of(host.side, host.line),
                            Mode::Split => data.diff.side_row_of(host.side, host.line),
                        },
                        key: host.key,
                        height: self.host_heights.get(&host.key).copied().unwrap_or(host.height),
                    })
                    .collect();
                host_rows.sort_by_key(|host| host.after);
                // Unified alone: a strip is only in a compact diff.
                let strip_rows: Vec<usize> = if strips { data.diff.blocks().iter().map(|block| block.rows.start).collect() } else { Vec::new() };
                Sheet::of_rows(&SheetInput {
                    mode,
                    rows: state.rows(mode),
                    regions: &data.regions,
                    open: &state.open,
                    wrapped: state.wrapped.as_deref(),
                    hosts: &host_rows,
                    strips: &strip_rows,
                })
            }
            (BodyKind::Image, _) => Sheet::with_body(Body::Image, state.picture_mode.height()),
            (BodyKind::Skeleton | BodyKind::Rows, _) => Sheet::with_body(Body::Skeleton, SKELETON_HEIGHT),
            _ => Sheet::with_body(Body::Note, NOTE_HEIGHT),
        };
    }

    fn restack(&mut self) {
        self.stack = Stack::new(self.files.iter().map(|state| state.sheet.height));
        self.stack_epoch += 1;
    }

    /// Run `change`, which may change the height of anything, and keep what
    /// is at the top of the viewport where it is.
    fn anchored(&mut self, change: impl FnOnce(&mut Self)) {
        let anchor = self.anchor();
        let lead = self.lead;
        change(self);
        self.restack();
        match anchor {
            Some(anchor) => self.restore(anchor),
            // Above the first file: only the status row can have moved it.
            None if self.scroll.top > 0. => self.scroll.shift(f64::from(self.lead - lead)),
            None => {}
        }
        let max = self.max_scroll();
        self.scroll.clamp(max);
    }

    fn anchor(&self) -> Option<Anchor> {
        let y = self.scroll.top - f64::from(self.lead);
        if y < 0. {
            return None;
        }
        let place = self.stack.file_at(y)?;
        let state = &self.files[place];
        let local = y - self.stack.top(place);
        let item = &state.sheet.items[state.sheet.item_at(local)];
        match (&item.kind, &state.data) {
            (ItemKind::Rows(rows), Some(data)) => {
                let (row, top) = row_in_span(rows, local - item.top, state.wrapped.as_deref());
                let line = row_line(&data.diff, self.mode, Side::New, row).or_else(|| row_line(&data.diff, self.mode, Side::Old, row));
                if line.is_some() {
                    return Some(Anchor { file: state.id, line, offset: local - item.top - top });
                }
            }
            // A fold row stands for the first line it hides.
            (ItemKind::Fold(region), Some(data)) => {
                if let (Some(fold), Some(open)) = (data.regions.get(*region), state.open.get(*region)) {
                    let line = fold.new.start + open.hidden(fold.len()).start;
                    return Some(Anchor { file: state.id, line: Some((Side::New, line)), offset: local - item.top });
                }
            }
            // The editor shows a line of the new side per row.
            (ItemKind::Body(Body::Editor), _) => {
                let within = (local - item.top).max(0.);
                let line = (within / f64::from(LINE_HEIGHT)).floor();
                return Some(Anchor { file: state.id, line: Some((Side::New, line as usize)), offset: within - line * f64::from(LINE_HEIGHT) });
            }
            _ => {}
        }
        Some(Anchor { file: state.id, line: None, offset: local })
    }

    fn restore(&mut self, anchor: Anchor) {
        let Some(place) = self.place(anchor.file) else {
            return;
        };
        let state = &self.files[place];
        let top = self.file_top(place);
        let row_top = anchor.line.and_then(|(side, line)| {
            if state.body == BodyKind::Editing {
                // In the editor every line of the new side has a row; a
                // removed line is where the next line that stayed is.
                let line = match (side, &state.data) {
                    (Side::Old, Some(data)) => {
                        let from = data.diff.row_of(Side::Old, line.min(data.diff.old_lines().len().saturating_sub(1)));
                        (from..data.diff.row_count()).find_map(|row| data.diff.row(row).new).unwrap_or(data.diff.new_lines().len())
                    }
                    _ => line,
                };
                return Some(f64::from(HEADER_HEIGHT) + line as f64 * f64::from(LINE_HEIGHT));
            }
            let data = state.data.as_ref()?;
            let last = data.diff.lines(side).len().checked_sub(1)?;
            let row = self.row_of(data, side, line.min(last));
            state.sheet.row_top(row, state.wrapped.as_deref()).or_else(|| {
                // Folded away: the fold row that holds the line stands for it.
                let item = state.sheet.items.get(state.sheet.items.partition_point(|item| item.row <= row).checked_sub(1)?)?;
                matches!(item.kind, ItemKind::Fold(_)).then_some(item.top)
            })
        });
        let wanted = match row_top {
            Some(row_top) => top + row_top + anchor.offset,
            None if anchor.line.is_some() => top,
            None => top + anchor.offset.min(state.sheet.height),
        };
        self.scroll.shift(wanted - self.scroll.top);
    }

    /// The row that shows `line` of `side`, in the mode's numbering.
    pub(crate) fn row_of(&self, data: &FileData, side: Side, line: usize) -> usize {
        match self.mode {
            Mode::Unified => data.diff.row_of(side, line),
            Mode::Split => data.diff.side_row_of(side, line),
        }
    }

    /// Start reading the files whose rows are wanted, those on screen first.
    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.running < READS {
            let visible = self.in_view.clone().find(|&place| self.files.get(place).is_some_and(|state| state.want));
            let id = match visible {
                Some(place) => self.files[place].id,
                None => loop {
                    let Some(id) = self.wanted.pop_front() else {
                        return;
                    };
                    if self.state(id).is_some_and(|state| state.want) {
                        break id;
                    }
                },
            };
            let Some(place) = self.place(id) else {
                continue;
            };
            self.files[place].want = false;
            self.files[place].reading = true;
            self.running += 1;
            let hide = self.hide_whitespace;
            let texts = self.set.update(cx, |set, cx| set.load_texts(id, cx));
            let asked = Instant::now();
            // The texts go straight from their read to the diff, both off
            // the UI thread, which hears of the file once: when it is done.
            let work = cx.background_executor().spawn(async move {
                let texts = texts.await?;
                Ok(match plain_texts(&texts) {
                    Ok((old, new)) => {
                        let read = asked.elapsed();
                        let data = FileData::new(texts.revision, old, new, hide);
                        log::debug!(
                            "changes: {} + {} lines read in {} ms, diffed in {} ms",
                            data.diff.old_lines().len(),
                            data.diff.new_lines().len(),
                            read.as_millis(),
                            (asked.elapsed() - read).as_millis()
                        );
                        Loaded::Data(data, hide)
                    }
                    Err(why) => Loaded::Opaque(why),
                })
            });
            cx.spawn(async move |this, cx| {
                let loaded = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.running -= 1;
                    this.loaded(id, loaded, cx);
                    this.pump(cx);
                });
            })
            .detach();
        }
    }

    fn loaded(&mut self, id: FileId, loaded: Result<Loaded, SharedString>, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        let viewport_top = self.scroll.top;
        let was = self.files[place].sheet.height;
        self.anchored(|this| {
            let state = &mut this.files[place];
            state.reading = false;
            state.failed = None;
            state.opaque = None;
            match loaded {
                Ok(Loaded::Data(data, hides)) => {
                    // Decisions stay with the blocks that are still there.
                    state.marks.retain(|block, _| data.diff.block_with_id(*block).is_some());
                    state.data = Some(Arc::new(data));
                    state.data_hides = hides;
                    state.colors = None;
                    state.open.clear();
                    state.found = None;
                }
                Ok(Loaded::Opaque(why)) => state.opaque = Some(why),
                Err(message) => state.failed = Some(message),
            }
            state.epoch += 1;
            this.lay_out(place, cx);
        });
        // Lines of the text read before may be other lines now.
        if self.selection.is_some_and(|selection| selection.anchor.file == id || selection.head.file == id) {
            self.set_selection(None, cx);
        }
        // The keys stay on their change while it is still one.
        let gone = |block: BlockId| !self.files[place].data.as_ref().is_some_and(|data| data.diff.block_with_id(block).is_some());
        if self.current.is_some_and(|(file, block)| file == id && gone(block)) {
            self.current = None;
        }
        if self.hover_block.is_some_and(|(file, block)| file == id && gone(block)) {
            self.hover_block = None;
        }
        self.lookup.forget(id);
        if self.find.is_some() {
            self.search_file(place, cx);
        }
        // Rows arriving in view grow from the header instead of popping in.
        let top = self.file_top(place);
        let grew = (self.files[place].sheet.height - was) as f32;
        if self.first_rows && grew != 0. && top >= viewport_top && top < viewport_top + f64::from(self.geometry.height) {
            self.slide_from(top + was.min(self.files[place].sheet.height), grew, FOLD_OPEN_EASE, cx);
        }
        // A jump was waiting for these rows.
        if self.reveal.is_some_and(|(file, ..)| file == id) {
            self.finish_reveal(cx);
        }
        cx.notify();
    }

    /// Colour both sides of file `place` off the UI thread, once per diff.
    fn color(&mut self, place: usize, cx: &mut Context<Self>) {
        let state = &mut self.files[place];
        let Some(data) = state.data.clone() else {
            return;
        };
        if state.coloring || state.colors.is_some() {
            return;
        }
        let id = state.id;
        let Some(file) = self.set.read(cx).file(id) else {
            return;
        };
        let new_language = language_for(std::path::Path::new(&*file.display));
        let old_language = file.old_display.as_ref().map_or(new_language, |old| language_for(std::path::Path::new(&**old)));
        if new_language == "text" && old_language == "text" {
            state.colors = Some(Arc::new([Highlights::default(), Highlights::default()]));
            return;
        }
        state.coloring = true;
        let theme = cx.theme().highlight_theme.clone();
        let work = cx.background_executor().spawn(async move {
            let colors = [Highlights::new(&data.old, old_language, &theme), Highlights::new(&data.new, new_language, &theme)];
            (data.revision, colors)
        });
        cx.spawn(async move |this, cx| {
            let (revision, colors) = work.await;
            let _ = this.update(cx, |this, cx| {
                let Some(place) = this.place(id) else {
                    return;
                };
                let state = &mut this.files[place];
                state.coloring = false;
                if state.data.as_ref().is_some_and(|data| data.revision == revision) {
                    let coloured = !(colors[0].is_empty() && colors[1].is_empty());
                    state.colors = Some(Arc::new(colors));
                    if coloured {
                        state.epoch += 1;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Drop the colours of files long out of view, so a change of a
    /// thousand files does not keep a thousand files' spans.
    fn forget_colors(&mut self) {
        let coloured = self.files.iter().filter(|state| state.colors.is_some()).count();
        if coloured <= COLOURED_FILES * 2 {
            return;
        }
        let mut seen: Vec<u64> = self.files.iter().filter(|state| state.colors.is_some()).map(|state| state.seen).collect();
        seen.sort_unstable_by(|a, b| b.cmp(a));
        let keep_from = seen[COLOURED_FILES];
        for state in &mut self.files {
            if state.colors.is_some() && state.seen < keep_from && !state.coloring {
                state.colors = None;
            }
        }
    }

    /// Slide what is at or below `at` into place from `by` away.
    fn slide_from(&mut self, at: f64, by: f32, base: Duration, cx: &App) {
        let duration = motion::duration(base, cx);
        self.slide = (!duration.is_zero() && by != 0.).then(|| Slide { at, by: -by, started: Instant::now(), duration });
    }

    /// What every frame does before anything is drawn: take the viewport,
    /// step what moves, and note what is on screen. Whether another frame
    /// is needed.
    pub(crate) fn begin_frame(&mut self, bounds: Bounds<Pixels>, advance: f32, cx: &mut Context<Self>) -> bool {
        self.frame += 1;
        self.origin = bounds.origin;
        let theme = tokens(cx).id;
        if theme != self.theme {
            self.theme = theme;
            self.shape_epoch += 1;
            for state in &mut self.files {
                state.colors = None;
            }
        }
        let geometry = Geometry::new(f32::from(bounds.size.width), f32::from(bounds.size.height), self.mode, advance, self.compact);
        if geometry != self.geometry {
            let rewrap = self.wrap && geometry.columns != self.geometry.columns;
            let reshape = geometry.columns != self.geometry.columns || geometry.advance != self.geometry.advance;
            self.geometry = geometry;
            if reshape {
                self.shape_epoch += 1;
            }
            if rewrap {
                self.anchored(|this| (0..this.files.len()).for_each(|place| this.lay_out(place, cx)));
            }
        }
        if std::mem::take(&mut self.host_stale) {
            self.anchored(|this| (0..this.files.len()).for_each(|place| this.lay_out(place, cx)));
            // Heights just measured may have moved the row asked for.
            self.keep_host_shown(cx);
        } else if let Some((_, _, drawn)) = &mut self.show_host {
            if *drawn {
                self.show_host = None;
            } else {
                *drawn = true;
            }
        }
        let mut moving = self.scroll.step();
        moving |= self.drag_scroll(cx);
        let max = self.max_scroll();
        self.scroll.clamp(max);
        if self.slide.is_some_and(|slide| slide.done()) {
            self.slide = None;
        }
        moving |= self.slide.is_some();
        if let Some(fresh) = &self.fresh {
            match fresh.left {
                Some(left) if left.elapsed() >= FRESH_FADE => self.fresh = None,
                Some(_) => moving = true,
                None => {}
            }
        }
        if !self.wrap {
            self.scroll_x = self.scroll_x.clamp(0., self.max_scroll_x());
        } else {
            self.scroll_x = 0.;
        }

        // What is on screen: its rows are read first and take colours.
        let top = self.scroll.top - f64::from(self.lead);
        let first = self.stack.file_at(top.max(0.)).unwrap_or(0);
        let mut end = first;
        while end < self.files.len() && self.stack.top(end) < top + f64::from(self.geometry.height) {
            end += 1;
        }
        let top_file = self.files.get(first).map(|state| state.id);
        if self.in_view != (first..end) || self.top_file != top_file {
            self.in_view = first..end;
            self.top_file = top_file;
            cx.emit(SurfaceEvent::InView);
            if self.files[first..end].iter().any(|state| state.want) {
                self.pump(cx);
            }
        }
        for place in first..end {
            self.files[place].seen = self.frame;
            if self.files[place].body == BodyKind::Rows {
                self.color(place, cx);
            }
            if self.news_at == Some(self.files[place].id) {
                self.news = 0;
                self.news_at = None;
            }
        }
        if self.frame.is_multiple_of(256) {
            self.forget_colors();
        }
        if !self.first_rows && self.files[first..end].iter().any(|state| state.body == BodyKind::Rows) {
            self.first_rows = true;
            log::info!("changes: first rows {} ms after opening {}", self.opened.elapsed().as_millis(), self.set.read(cx).title());
        }
        moving
    }

    /// How far the code can scroll sideways: the widest line on screen
    /// files, less the room there is.
    pub(crate) fn max_scroll_x(&self) -> f32 {
        let columns = self.files[self.in_view.start.min(self.files.len())..self.in_view.end.min(self.files.len())]
            .iter()
            .filter(|state| state.body == BodyKind::Rows)
            .filter_map(|state| state.data.as_ref())
            .map(|data| data.columns)
            .max()
            .unwrap_or(0);
        (columns as f32 * self.geometry.advance + CODE_PAD - self.geometry.code_width()).max(0.)
    }

    /// Scroll by a wheel turn or a touchpad pan.
    pub(crate) fn scroll_by(&mut self, delta: Point<Pixels>, eased: bool, cx: &mut Context<Self>) {
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if dy != 0. {
            let target = (self.scroll.target - f64::from(dy)).clamp(0., self.max_scroll());
            let smooth = eased && cx.try_global::<ScrollMotion>().is_none_or(|motion| motion.smooth);
            self.scroll.glide(target, if smooth { motion::duration(WHEEL_EASE, cx) } else { Duration::ZERO });
        }
        if dx != 0. && !self.wrap {
            self.scroll_x = (self.scroll_x - dx).clamp(0., self.max_scroll_x());
        }
        self.close_card(cx);
        self.close_editor_hover(cx);
        self.forget_hover();
        cx.notify();
    }

    /// Put `top` of the content at the top of the viewport.
    pub(crate) fn scroll_to(&mut self, top: f64, glide: bool, cx: &mut Context<Self>) {
        let top = top.clamp(0., self.max_scroll());
        self.scroll.glide(top, if glide { motion::duration(JUMP_EASE, cx) } else { Duration::ZERO });
        self.close_card(cx);
        self.close_editor_hover(cx);
        self.forget_hover();
        cx.notify();
    }

    /// Scroll to the header of `id`.
    pub fn jump_to_file(&mut self, id: FileId, cx: &mut Context<Self>) {
        if let Some(place) = self.place(id) {
            self.scroll_to(self.file_top(place), true, cx);
        }
    }

    /// The file after (or before) the one at the top of the viewport.
    pub fn step_file(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.files.is_empty() {
            return;
        }
        // Where the glide is going counts, so quick presses add up.
        let at = self.scroll.target - f64::from(self.lead);
        let current = self.stack.file_at(at.max(0.)).unwrap_or(0);
        let on_header = (at - self.stack.top(current)).abs() < 1.;
        let place = match (forward, on_header) {
            (true, _) => (current + 1).min(self.files.len() - 1),
            (false, true) => current.saturating_sub(1),
            (false, false) => current,
        };
        self.scroll_to(self.file_top(place), true, cx);
    }

    /// Go to what changed below while the viewport was elsewhere.
    pub fn show_news(&mut self, cx: &mut Context<Self>) {
        match self.news_at.take() {
            Some(id) => self.jump_to_file(id, cx),
            None => self.scroll_to(f64::MAX, true, cx),
        }
        self.news = 0;
    }

    pub fn set_wrap(&mut self, wrap: bool, cx: &mut Context<Self>) {
        if self.wrap == wrap {
            return;
        }
        self.anchored(|this| {
            this.wrap = wrap;
            this.scroll_x = 0.;
            this.shape_epoch += 1;
            (0..this.files.len()).for_each(|place| this.lay_out(place, cx));
        });
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// A narrow host's diff (the watch view's inspector), in unified: one
    /// line-number column (the new line's number, or a removed line's old
    /// one) so the code keeps the room the second took, and each change's
    /// actions in a row above it rather than in a bar over its code.
    pub fn set_compact(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.compact == compact {
            return;
        }
        self.anchored(|this| {
            this.compact = compact;
            this.geometry = Geometry::new(this.geometry.width, this.geometry.height, this.mode, this.geometry.advance, compact);
            this.shape_epoch += 1;
            (0..this.files.len()).for_each(|place| this.lay_out(place, cx));
        });
        cx.notify();
    }

    /// Count lines that differ only in whitespace as unchanged. Every file
    /// is diffed again; its rows stay as they are until then.
    pub fn set_hide_whitespace(&mut self, hide: bool, cx: &mut Context<Self>) {
        if self.hide_whitespace == hide {
            return;
        }
        self.hide_whitespace = hide;
        self.anchored(|this| (0..this.files.len()).for_each(|place| this.lay_out(place, cx)));
        self.pump(cx);
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// Open every fold of every file, or fold them all again.
    pub fn set_all_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.all_open = open;
        self.fresh = None;
        self.anchored(|this| {
            for place in 0..this.files.len() {
                let state = &mut this.files[place];
                let Some(data) = &state.data else {
                    continue;
                };
                for (fold, region) in state.open.iter_mut().zip(&data.regions) {
                    *fold = FoldOpen::default();
                    if open {
                        fold.open_all(region.len());
                    }
                }
                this.lay_out(place, cx);
            }
        });
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// Open fold `region` of `id`: from its top (Down), from its bottom
    /// (Up), or all of it.
    pub(crate) fn open_fold(&mut self, id: FileId, region: usize, how: FoldStep, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        let state = &self.files[place];
        let Some(data) = state.data.clone() else {
            return;
        };
        let (Some(fold), Some(open)) = (data.regions.get(region), state.open.get(region).copied()) else {
            return;
        };
        let len = fold.len();
        let hidden = open.hidden(len);
        if hidden.is_empty() {
            return;
        }
        let lines = fold.new.start + hidden.start..fold.new.start + hidden.end;
        let mut next = open;
        // Where the new rows start growing: under the rows already shown
        // from the top, or at the fold row for rows shown above the bottom.
        let fold_top = self.fold_top(place, region).unwrap_or(0.);
        let grows_at = match how {
            FoldStep::Down(most) => {
                next.open_down(model::step_down(&data.new, data.diff.new_lines(), lines, most), len);
                fold_top
            }
            FoldStep::Up(most) => {
                next.open_up(model::step_up(&data.new, data.diff.new_lines(), lines, most), len);
                fold_top + f64::from(model::FOLD_HEIGHT)
            }
            FoldStep::All => {
                next.open_all(len);
                fold_top
            }
        };
        let before = self.files[place].sheet.height;
        self.set_fold(place, region, next, cx);
        let grew = (self.files[place].sheet.height - before) as f32;
        self.slide_from(self.file_top(place) + grows_at, grew, FOLD_OPEN_EASE, cx);
        self.fresh = Some(Fresh { file: id, region, entered: false, left: None });
        cx.notify();
    }

    /// Fold `region` of `id` again.
    pub(crate) fn close_fold(&mut self, id: FileId, region: usize, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        if !self.files[place].open.get(region).is_some_and(FoldOpen::is_touched) {
            return;
        }
        let before = self.files[place].sheet.height;
        self.set_fold(place, region, FoldOpen::default(), cx);
        let shrank = (self.files[place].sheet.height - before) as f32;
        let at = self.fold_top(place, region).unwrap_or(0.) + f64::from(model::FOLD_HEIGHT);
        self.slide_from(self.file_top(place) + at, shrank, FOLD_CLOSE_EASE, cx);
        self.all_open = false;
        if self.fresh.as_ref().is_some_and(|fresh| fresh.file == id && fresh.region == region) {
            self.fresh = None;
        }
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    fn set_fold(&mut self, place: usize, region: usize, open: FoldOpen, cx: &mut Context<Self>) {
        // The fold row stays where it is on screen when it is what the
        // pointer is on; rows above it do not move either way.
        self.anchored(|this| {
            this.files[place].open[region] = open;
            this.lay_out(place, cx);
        });
    }

    /// The top of the fold row of `region` in file `place`, from the top of
    /// the file.
    fn fold_top(&self, place: usize, region: usize) -> Option<f64> {
        self.files[place].sheet.items.iter().find(|item| item.kind == ItemKind::Fold(region)).map(|item| item.top)
    }

    /// Collapse or expand the body of `id`.
    pub fn toggle_collapsed(&mut self, id: FileId, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        // A file is collapsed as a diff: the editor on it closes first, and
        // stays open when closing would lose text.
        if self.editing_file() == Some(id) && !self.finish_editing(cx) {
            return;
        }
        let state = &mut self.files[place];
        if state.viewed {
            // Opening a viewed file is looking at it again.
            state.viewed = false;
            state.collapsed = false;
        } else {
            state.collapsed = !state.collapsed;
        }
        self.body_changed(place, cx);
    }

    /// Mark `id` viewed (its body collapses and the scroll settles on the
    /// next file) or not viewed.
    pub fn set_viewed(&mut self, id: FileId, viewed: bool, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        if viewed && self.editing_file() == Some(id) && !self.finish_editing(cx) {
            return;
        }
        if self.files[place].viewed == viewed {
            return;
        }
        self.files[place].viewed = viewed;
        if !viewed {
            self.files[place].collapsed = false;
        }
        self.body_changed(place, cx);
        if viewed {
            // The header that follows comes to where this one's body was.
            let top = self.file_top(place);
            if self.scroll.target > top || top + f64::from(HEADER_HEIGHT) > self.scroll.target + f64::from(self.geometry.height) {
                self.scroll_to(top, true, cx);
            }
        }
    }

    /// Show the diff of a generated file.
    pub(crate) fn show_generated(&mut self, id: FileId, cx: &mut Context<Self>) {
        if let Some(place) = self.place(id) {
            self.files[place].show_generated = true;
            self.body_changed(place, cx);
        }
    }

    /// Read a file again after a read that failed.
    pub(crate) fn retry(&mut self, id: FileId, cx: &mut Context<Self>) {
        if let Some(place) = self.place(id) {
            self.set.update(cx, |set, _| set.forget_texts(id));
            self.files[place].failed = None;
            self.body_changed(place, cx);
        }
    }

    /// The body of file `place` is another one now: lay it out and slide
    /// what is below it into place.
    fn body_changed(&mut self, place: usize, cx: &mut Context<Self>) {
        let before = self.files[place].sheet.height;
        let top = self.file_top(place);
        // The header acted on stays put, even when it was pinned over the
        // middle of its file.
        let pinned = self.scroll.top > top;
        if pinned {
            self.scroll.jump(top);
        }
        self.anchored(|this| this.lay_out(place, cx));
        let changed = (self.files[place].sheet.height - before) as f32;
        let at = self.file_top(place) + before.min(self.files[place].sheet.height);
        if !pinned {
            self.slide_from(at, changed, COLLAPSE_EASE, cx);
        }
        self.pump(cx);
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// The pointer is over a file's row (or over no row): the host's lane
    /// follows it, and the tint on freshly opened rows goes once the
    /// pointer has been on them and left.
    pub(crate) fn pointer_at(&mut self, at: Option<(FileId, usize, Option<Side>)>, cx: &mut Context<Self>) {
        if self.host.is_some() && self.hovered != at {
            self.hovered = at;
            cx.notify();
        }
        let Some(fresh) = &mut self.fresh else {
            return;
        };
        let inside = at.is_some_and(|(id, row, _)| {
            id == fresh.file
                && self.places.get(&id).and_then(|&place| self.files[place].data.as_ref()).is_some_and(|data| {
                    data.regions.get(fresh.region).is_some_and(|region| {
                        let start = region.start(self.mode);
                        (start..start + region.len()).contains(&row)
                    })
                })
        });
        if inside {
            fresh.entered = true;
            fresh.left = None;
        } else if fresh.entered && fresh.left.is_none() {
            fresh.left = Some(Instant::now());
            cx.notify();
        }
    }

    /// Open the file in the editor, at its first change.
    pub(crate) fn open_in_editor(&mut self, id: FileId, cx: &mut Context<Self>) {
        let Some(file) = self.set.read(cx).file(id) else {
            return;
        };
        let Some(path) = file.new_path.clone().or_else(|| file.old_path.clone()) else {
            return;
        };
        let line = self
            .state(id)
            .and_then(|state| state.data.as_ref())
            .and_then(|data| data.diff.blocks().first().map(|block| block.new.start as u32 + 1))
            .unwrap_or(0);
        cx.emit(SurfaceEvent::Open { path, line, column: 1 });
    }
}

/// How a fold opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FoldStep {
    /// On from the change above, this many lines at most.
    Down(usize),
    /// Back from the change below.
    Up(usize),
    All,
}

/// Both sides as text, or why there are no rows to show.
fn plain_texts(texts: &FileTexts) -> Result<(Arc<str>, Arc<str>), SharedString> {
    let side = |side: &SideText| match side {
        SideText::Absent => Ok(Arc::<str>::from("")),
        SideText::Text(text) => Ok(text.clone()),
        SideText::Unknown => Err(SharedString::new_static("What this file held before was not recorded, so there is nothing to compare.")),
        SideText::Binary { .. } => Err(SharedString::new_static("This file is not text.")),
    };
    Ok((side(&texts.old)?, side(&texts.new)?))
}

actions!(
    dove_changes,
    [
        /// Scroll to the next file of the change.
        NextFile,
        /// Scroll to the previous file of the change.
        PreviousFile,
        /// Go to what changed below while reading.
        ShowNews,
        /// Wrap long lines, or scroll them sideways.
        ToggleWrap,
        /// Count lines that differ only in whitespace as unchanged, or not.
        ToggleWhitespace,
        /// Open every fold of every file, or fold them all again.
        ToggleAllFolds,
        /// Go to the next change.
        NextChange,
        /// Go to the previous change.
        PreviousChange,
        /// Open the fold nearest the pointer (or the change the keys are on).
        OpenFoldHere,
        /// Fold the opened lines here again.
        FoldAgain,
        /// Mark the file here viewed and go to the next file.
        MarkViewed,
        /// Open the file here in the editor.
        OpenInEditor,
        /// Find in the diff.
        Find,
        /// Go to the next match of the search.
        FindNext,
        /// Go to the previous match of the search.
        FindPrevious,
        /// Close the search, else let go of the selection.
        Cancel,
        /// Copy the selected text or lines.
        CopySelection,
        /// Select the text of every file.
        SelectEverything,
        /// Go to the definition of the name under the pointer or the cursor.
        GoToDefinition,
        /// Show the two sides in one column, or side by side.
        ToggleLayout,
        /// Put the caret in the files panel's filter.
        FilterFiles,
        /// Keep the change here (an agent's change).
        KeepHere,
        /// Take Keep back from the change here.
        UnkeepHere,
        /// Undo the change here (an agent's), or discard it (the working tree's).
        UndoHere,
        /// Put back what Undo or Discard last threw away.
        PutBack,
        /// Stage the change here, or take it out of what is staged.
        StageHere,
        /// Keep every change of an agent that is still pending.
        KeepEverything,
        /// Edit the file here in place: its rows become the editor.
        EditHere,
        /// Leave the editor inside the diff: the file is written and its
        /// rows come back.
        FinishEdit,
        /// Write the file being edited inside the diff now.
        SaveEdit,
    ]
);

/// The surface's keys.
pub fn register(cx: &mut App) {
    let context = Some(crate::actions::CHANGES_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("]", NextFile, context),
        KeyBinding::new("[", PreviousFile, context),
        KeyBinding::new("end", ShowNews, context),
        KeyBinding::new("w", ToggleWrap, context),
        KeyBinding::new("h", ToggleWhitespace, context),
        KeyBinding::new("shift-x", ToggleAllFolds, context),
        KeyBinding::new("j", NextChange, context),
        KeyBinding::new("k", PreviousChange, context),
        KeyBinding::new("x", OpenFoldHere, context),
        KeyBinding::new("z", FoldAgain, context),
        KeyBinding::new("v", MarkViewed, context),
        KeyBinding::new("o", OpenInEditor, context),
        KeyBinding::new(secondary!("f"), Find, context),
        KeyBinding::new("f3", FindNext, context),
        KeyBinding::new("shift-f3", FindPrevious, context),
        KeyBinding::new("escape", Cancel, context),
        KeyBinding::new(secondary!("c"), CopySelection, context),
        KeyBinding::new(secondary!("a"), SelectEverything, context),
        KeyBinding::new("f12", GoToDefinition, context),
        KeyBinding::new("l", ToggleLayout, context),
        KeyBinding::new("/", FilterFiles, context),
        KeyBinding::new("y", KeepHere, context),
        KeyBinding::new("shift-y", UnkeepHere, context),
        KeyBinding::new("u", UndoHere, context),
        KeyBinding::new("shift-u", PutBack, context),
        KeyBinding::new("s", StageHere, context),
        KeyBinding::new("space", StageHere, context),
        KeyBinding::new(secondary!("y"), KeepEverything, context),
        KeyBinding::new("e", EditHere, context),
        KeyBinding::new("enter", EditHere, context),
        KeyBinding::new(secondary!("i"), crate::actions::AskAgentAboutSelection, context),
        KeyBinding::new("escape", FinishEdit, Some(edit::EDIT_CONTEXT)),
        KeyBinding::new(secondary!("s"), SaveEdit, Some(edit::EDIT_CONTEXT)),
        // The editor's go to definition, as in a file pane.
        KeyBinding::new("f12", gpui_kit::component::input::GoToDefinition, Some("DoveChangesEdit > Input")),
    ]);
    // The find bar and the editor of a file being edited are inside the
    // surface: there the single keys type.
    for context in [find::FIND_CONTEXT, edit::EDIT_CONTEXT] {
        cx.bind_keys(TYPED_KEYS.iter().map(|key| KeyBinding::new(key, NoAction, Some(context))));
    }
}

/// The surface's keys that are also characters to type.
pub(crate) const TYPED_KEYS: [&str; 20] = ["]", "[", "w", "h", "shift-x", "j", "k", "x", "z", "v", "o", "l", "/", "y", "shift-y", "u", "shift-u", "s", "space", "e"];

impl Render for DiffSurface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keys_follow_editor(window, cx);
        let t = tokens(cx);
        let state = self.set.read(cx).state().clone();
        let empty = self.files.is_empty().then(|| self.empty_state(&state, window, cx));
        let rows = paint::SurfaceElement::new(cx.entity());
        let fade = motion::duration(LAYOUT_FADE, cx);
        let rows = if self.layouts > 0 && !fade.is_zero() {
            div()
                .size_full()
                .child(rows)
                .with_animation(("diff-layout", self.layouts), Animation::new(fade), |rows, shown| rows.opacity(shown))
                .into_any_element()
        } else {
            rows.into_any_element()
        };
        div()
            .id("diff-surface")
            .key_context(crate::actions::CHANGES_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &NextFile, _, cx| this.step_file(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousFile, _, cx| this.step_file(false, cx)))
            .on_action(cx.listener(|this, _: &ShowNews, _, cx| this.show_news(cx)))
            .on_action(cx.listener(|this, _: &ToggleWrap, _, cx| this.set_wrap(!this.wrap, cx)))
            .on_action(cx.listener(|this, _: &ToggleWhitespace, _, cx| this.set_hide_whitespace(!this.hide_whitespace, cx)))
            .on_action(cx.listener(|this, _: &ToggleAllFolds, _, cx| this.set_all_open(!this.all_open, cx)))
            .on_action(cx.listener(|this, _: &NextChange, _, cx| this.step_change(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousChange, _, cx| this.step_change(false, cx)))
            .on_action(cx.listener(|this, _: &OpenFoldHere, _, cx| this.open_fold_here(cx)))
            .on_action(cx.listener(|this, _: &FoldAgain, _, cx| this.fold_again_here(cx)))
            .on_action(cx.listener(|this, _: &MarkViewed, _, cx| this.view_here(cx)))
            .on_action(cx.listener(|this, _: &OpenInEditor, _, cx| this.open_here(cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.find_step(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.find_step(false, cx)))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| this.cancel(window, cx)))
            .on_action(cx.listener(|this, _: &CopySelection, _, cx| this.copy_selection(cx)))
            .on_action(cx.listener(|this, _: &SelectEverything, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &GoToDefinition, window, cx| this.go_to_definition(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleLayout, _, cx| {
                let other = match this.mode {
                    Mode::Unified => Mode::Split,
                    Mode::Split => Mode::Unified,
                };
                this.set_mode(other, cx);
            }))
            .on_action(cx.listener(|this, _: &KeepHere, _, cx| this.act_here(Act::Keep, cx)))
            .on_action(cx.listener(|this, _: &UnkeepHere, _, cx| this.unkeep_here(cx)))
            .on_action(cx.listener(|this, _: &UndoHere, _, cx| this.act_here(Act::Undo, cx)))
            .on_action(cx.listener(|this, _: &PutBack, _, cx| this.put_back(cx)))
            .on_action(cx.listener(|this, _: &StageHere, _, cx| this.act_here(Act::Stage, cx)))
            .on_action(cx.listener(|this, _: &KeepEverything, _, cx| this.act_on_everything(Act::Keep, cx)))
            .on_action(cx.listener(|this, _: &EditHere, window, cx| this.edit_here(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::AskAgentAboutSelection, _, cx| this.ask_about_selection(cx)))
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .child(rows)
            .children(empty)
            .children(self.news_pill(cx))
            .children(self.discarded_pill(cx))
            .children(self.find_bar(cx))
            .children(self.lookup.card())
            .children(self.editing.as_ref().and_then(|editing| editing.card.clone()))
    }
}
