//! The nest overview: every block of one workspace as a card, over a scrim.
//!
//! The workspace feeds it plain [`NestCard`]s and listens for [`NestEvent`]s;
//! the nest never touches panes. Cards zoom in from slightly larger and fade,
//! staggered, when it opens and reverse when it closes; the selection ring
//! springs from card to card. File and markdown cards draw a schematic of the
//! file's first lines (rounded bars in the theme's syntax colours), read once
//! per [`NestView::set_cards`] on the background executor.

use std::{
    collections::HashMap,
    io::Read as _,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    motion,
    panes::file_icon,
    theme::{Tokens, tokens},
};

/// Space between cards.
const CARD_GAP: f32 = 24.;
const MAX_COLUMNS: usize = 4;
/// Cards shrink to fit the window, down to this fraction of their size;
/// past that the grid scrolls.
const MIN_SCALE: f32 = 0.62;
/// The card's footer: its 296 height less the 240 thumbnail and the 1px
/// hairline on each side.
const FOOTER_HEIGHT: f32 = 54.;
const SIDE_MARGIN: f32 = 64.;
/// Room above the grid (for the header) and below it (for the hint bar):
/// the design's cards start 176 down a 900-high window and end 108 above
/// its bottom.
const TOP_MARGIN: f32 = 176.;
const BOTTOM_MARGIN: f32 = 108.;
const HINT_BAR_BOTTOM: f32 = 26.;
const HINT_BAR_WIDTH: f32 = 500.;
/// The hint bar's glass is at least 80% opaque (`glass_bg` is 70%; Solid
/// keeps its higher alpha).
const HINT_BAR_ALPHA: f32 = 0.80;
/// The design's `auto` line height (Inter's own metrics), not GPUI's 1.618.
const LINE_HEIGHT: f32 = 1.21;

// The header: the workspace pill and the shortcut hint under it.
const HEADER_HEIGHT: f32 = 120.;
const HEADER_TOP: f32 = 26.;
const HEADER_GAP: f32 = 14.;
const HEADER_HINT_SIZE: f32 = 12.;
/// The pill's well is black at 19%: the theme's shadow colour (50% in
/// Dusk) scaled down to match.
const SWITCHER_SHADE: f32 = 0.38;
const WORKSPACE_NAME_SIZE: f32 = 13.5;
const WORKSPACE_COUNT_SIZE: f32 = 12.;
const WORKSPACE_DOT: f32 = 24.;
const WORKSPACE_INITIALS_SIZE: f32 = 11.;

// Thumbnail schematic geometry, from the design's card.
const THUMB_PADDING: f32 = 16.;
const BAR_HEIGHT: f32 = 6.;
const BAR_GAP: f32 = 6.;
const ROW_GAP: f32 = 7.;
/// Width of one source character as a bar.
const CHAR_WIDTH: f32 = 3.4;
/// The widest a schematic line gets (the full-size card's inner width).
const LINE_WIDTH: f32 = 274.;
const MAX_ROWS: usize = 15;
/// How much of a file is read for its schematic.
const READ_BYTES: usize = 4096;

// Motion.
/// Cards start this much larger when the nest opens.
const ENTER_ZOOM: f32 = 0.06;
/// And grow this much as they leave.
const EXIT_ZOOM: f32 = 0.04;
const EXIT: Duration = Duration::from_millis(150);
const FADE: Duration = Duration::from_millis(180);
/// Settling tolerance of the entrance spring (fraction of the zoom).
const POP_EPSILON: f32 = 0.004;
/// Share of a card's entrance over which it fades in.
const FADE_SHARE: f32 = 0.55;

/// What a block is, for its thumbnail and icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NestKind {
    File(PathBuf),
    Markdown(PathBuf),
    Terminal,
    Git,
    Explorer,
    Welcome,
    Agent,
    Build,
    Problems,
    /// The test explorer and the test result pane.
    Tests,
}

/// One block of the workspace.
#[derive(Clone, Debug)]
pub struct NestCard {
    /// The block's panel; [`NestEvent::Open`] carries it back.
    pub id: EntityId,
    pub kind: NestKind,
    pub title: SharedString,
    pub subtitle: SharedString,
    /// A status pill: label and colour (e.g. `("edited", t.warning)`).
    pub status: Option<(SharedString, Hsla)>,
    /// The block that had focus when the nest opened.
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NestEvent {
    /// Open this block (a card was clicked, ↵ pressed, or [`NestView::commit`]).
    Open(EntityId),
    /// Esc or a click outside the cards.
    Dismissed,
}

/// The ink a schematic bar is drawn in, resolved against the active theme
/// at paint time so a theme switch needs no reload.
#[derive(Clone, Copy, Debug)]
enum Ink {
    Keyword,
    Text,
    Type,
    Function,
    String,
    Number,
    Comment,
    Punctuation,
    Title,
    Accent,
    Added,
    Modified,
    Muted,
}

impl Ink {
    fn color(self, t: &Tokens) -> Hsla {
        match self {
            Ink::Keyword => t.syntax.keyword,
            Ink::Text => t.text_secondary,
            Ink::Type => t.syntax.type_,
            Ink::Function => t.syntax.function,
            Ink::String => t.syntax.string,
            Ink::Number => t.syntax.number,
            Ink::Comment => t.syntax.comment,
            Ink::Punctuation => t.syntax.punctuation,
            Ink::Title => t.text,
            Ink::Accent => t.accent,
            Ink::Added => t.git_added,
            Ink::Modified => t.git_modified,
            Ink::Muted => t.text_muted,
        }
    }
}

/// What precedes a schematic line's bars.
#[derive(Clone, Copy, Debug)]
enum Lead {
    None,
    /// A task checkbox, ticked or not.
    Check(bool),
    /// A bullet or commit dot.
    Dot(Ink),
    /// A file-status or folder square.
    Square(Ink),
}

/// One line of a thumbnail schematic.
#[derive(Clone, Debug)]
struct Row {
    indent: f32,
    lead: Lead,
    /// Bars as (width, ink).
    bars: Vec<(f32, Ink)>,
    height: f32,
    /// A terminal cursor after the bars.
    cursor: bool,
}

impl Row {
    fn bars(indent: f32, bars: Vec<(f32, Ink)>) -> Self {
        Self {
            indent,
            lead: Lead::None,
            bars,
            height: BAR_HEIGHT,
            cursor: false,
        }
    }

    fn lead(indent: f32, lead: Lead, bars: Vec<(f32, Ink)>) -> Self {
        Self {
            lead,
            ..Self::bars(indent, bars)
        }
    }

    fn blank() -> Self {
        Self::bars(0., Vec::new())
    }
}

#[derive(Clone)]
enum Thumb {
    Rows(Rc<[Row]>),
    /// The welcome block: the brand mark.
    Brand,
    /// A file whose schematic is still being read.
    Pending,
}

struct Prepared {
    card: NestCard,
    thumb: Thumb,
}

/// Schematics of the blocks that have no file to read.
struct Schematics {
    terminal: Rc<[Row]>,
    git: Rc<[Row]>,
    explorer: Rc<[Row]>,
    agent: Rc<[Row]>,
}

impl Schematics {
    fn new() -> Self {
        use Ink::*;
        let terminal = vec![
            Row::bars(0., vec![(68., Accent), (35., Added)]),
            Row::bars(0., vec![(8., Accent), (137., Title)]),
            Row::bars(0., vec![(55., Added), (90., Text)]),
            Row::bars(0., vec![(55., Added), (62., Text)]),
            Row::bars(0., vec![(55., Added), (112., Text)]),
            Row::bars(0., vec![(55., Added), (75., Text)]),
            Row::bars(0., vec![(68., Accent), (35., Added)]),
            Row {
                cursor: true,
                ..Row::bars(0., vec![(8., Accent)])
            },
        ];
        let git = vec![
            Row::lead(0., Lead::Square(Added), vec![(88., Text), (24., Added)]),
            Row::lead(0., Lead::Square(Modified), vec![(88., Text), (24., Modified)]),
            Row::lead(0., Lead::Square(Modified), vec![(88., Text), (24., Modified)]),
            Row::blank(),
            Row::lead(0., Lead::Dot(Accent), vec![(115., Text)]),
            Row::lead(0., Lead::Dot(Muted), vec![(103., Text)]),
            Row::lead(0., Lead::Dot(Muted), vec![(91., Text)]),
            Row::lead(0., Lead::Dot(Muted), vec![(80., Text)]),
        ];
        let explorer = vec![
            Row::lead(0., Lead::Square(Type), vec![(70., Text)]),
            Row::lead(14., Lead::Square(Type), vec![(54., Text)]),
            Row::lead(28., Lead::Dot(Muted), vec![(80., Text)]),
            Row::lead(28., Lead::Dot(Muted), vec![(66., Text)]),
            Row::lead(28., Lead::Dot(Muted), vec![(92., Text)]),
            Row::lead(14., Lead::Square(Type), vec![(48., Text)]),
            Row::lead(28., Lead::Dot(Muted), vec![(74., Text)]),
            Row::lead(0., Lead::Dot(Muted), vec![(60., Text)]),
            Row::lead(0., Lead::Dot(Muted), vec![(84., Text)]),
        ];
        // A prompt, the agent's reply, an edit it made, and the composer.
        let agent = vec![
            Row::lead(0., Lead::Dot(Accent), vec![(96., Title)]),
            Row::blank(),
            Row::bars(0., vec![(140., Text)]),
            Row::bars(0., vec![(124., Text)]),
            Row::bars(0., vec![(86., Text)]),
            Row::lead(0., Lead::Square(Modified), vec![(72., Text), (24., Added)]),
            Row::blank(),
            Row {
                cursor: true,
                ..Row::bars(0., vec![(8., Accent)])
            },
        ];
        Self {
            terminal: terminal.into(),
            git: git.into(),
            explorer: explorer.into(),
            agent: agent.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Hidden,
    Open,
    Closing,
}

/// Card layout for one frame.
#[derive(Clone, Copy)]
struct Grid {
    cols: usize,
    card_w: f32,
    card_h: f32,
    width: f32,
    height: f32,
    /// Height available to the grid before it scrolls.
    view_h: f32,
}

impl Grid {
    fn new(count: usize, viewport: Size<Pixels>, t: &Tokens) -> Self {
        let count = count.max(1);
        let base_w = t.nest_card_width.as_f32();
        let base_h = t.nest_card_height.as_f32();
        let avail_w = (viewport.width.as_f32() - 2. * SIDE_MARGIN).max(base_w * MIN_SCALE);
        let view_h = (viewport.height.as_f32() - TOP_MARGIN - BOTTOM_MARGIN).max(base_h * MIN_SCALE);
        let mut cols = count.min(MAX_COLUMNS);
        while cols > 1 && cols as f32 * base_w * MIN_SCALE + (cols - 1) as f32 * CARD_GAP > avail_w {
            cols -= 1;
        }
        let rows = count.div_ceil(cols);
        let scale_w = (avail_w - (cols - 1) as f32 * CARD_GAP) / (cols as f32 * base_w);
        let scale_h = (view_h - (rows - 1) as f32 * CARD_GAP) / (rows as f32 * base_h);
        let scale = scale_w.min(scale_h).clamp(MIN_SCALE, 1.);
        let card_w = (base_w * scale).floor();
        let card_h = (base_h * scale).floor().max(FOOTER_HEIGHT + 2. * THUMB_PADDING);
        Self {
            cols,
            card_w,
            card_h,
            width: cols as f32 * card_w + (cols - 1) as f32 * CARD_GAP,
            height: rows as f32 * card_h + (rows - 1) as f32 * CARD_GAP,
            view_h,
        }
    }

    fn origin(&self, ix: usize) -> (f32, f32) {
        let col = ix % self.cols;
        let row = ix / self.cols;
        (
            col as f32 * (self.card_w + CARD_GAP),
            row as f32 * (self.card_h + CARD_GAP),
        )
    }
}

/// The nest overview of one workspace's blocks.
///
/// Render it as a full-window overlay at all times; it draws nothing while
/// hidden. The workspace calls [`NestView::hide`] in response to its events.
pub struct NestView {
    focus_handle: FocusHandle,
    cards: Vec<Prepared>,
    schematics: Schematics,
    /// Schematics of files read so far, kept for the current cards.
    file_thumbs: HashMap<PathBuf, Rc<[Row]>>,
    selected: usize,
    hovered: Option<usize>,
    phase: Phase,
    /// Bumped on every show and hide, so entrance and exit animations restart.
    generation: u64,
    /// Columns of the last layout, for up/down.
    cols: usize,
    scroll: ScrollHandle,
    /// Scroll the selection into view on the next frame.
    reveal: bool,
    /// Physical settle time of the entrance spring.
    pop_time: Duration,
    restore_focus: Option<FocusHandle>,
    load_task: Option<Task<()>>,
    close_task: Option<Task<()>>,
    /// The header pill's workspace: its initials and name. `None` hides it.
    workspace: Option<(SharedString, SharedString)>,
    /// "8 blocks", for the pill.
    blocks_label: SharedString,
}

impl EventEmitter<NestEvent> for NestView {}

impl Focusable for NestView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl NestView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (pop_time, _) = sampled_easing(motion::spring_pop(), POP_EPSILON);
        Self {
            focus_handle: cx.focus_handle(),
            cards: Vec::new(),
            schematics: Schematics::new(),
            file_thumbs: HashMap::new(),
            selected: 0,
            hovered: None,
            phase: Phase::Hidden,
            generation: 0,
            cols: 1,
            scroll: ScrollHandle::new(),
            reveal: false,
            pop_time,
            restore_focus: None,
            load_task: None,
            close_task: None,
            workspace: None,
            blocks_label: SharedString::default(),
        }
    }

    /// Replace the cards, in display order. The selection stays on the same
    /// block when it is still there. File and markdown schematics are read in
    /// the background; ones read before show at once.
    pub fn set_cards(&mut self, cards: Vec<NestCard>, cx: &mut Context<Self>) {
        let selected_id = self.cards.get(self.selected).map(|prepared| prepared.card.id);
        let mut to_read: Vec<(PathBuf, bool)> = Vec::new();
        let prepared: Vec<Prepared> = cards
            .into_iter()
            .map(|card| {
                let thumb = match &card.kind {
                    NestKind::File(path) | NestKind::Markdown(path) => {
                        let markdown = matches!(card.kind, NestKind::Markdown(_));
                        if !to_read.iter().any(|(queued, _)| queued == path) {
                            to_read.push((path.clone(), markdown));
                        }
                        self.file_thumbs
                            .get(path)
                            .map_or(Thumb::Pending, |rows| Thumb::Rows(rows.clone()))
                    }
                    // The build log reads like a terminal; problems like a
                    // list of changed files.
                    NestKind::Terminal | NestKind::Build => Thumb::Rows(self.schematics.terminal.clone()),
                    NestKind::Problems | NestKind::Tests => Thumb::Rows(self.schematics.git.clone()),
                    NestKind::Git => Thumb::Rows(self.schematics.git.clone()),
                    NestKind::Explorer => Thumb::Rows(self.schematics.explorer.clone()),
                    NestKind::Agent => Thumb::Rows(self.schematics.agent.clone()),
                    NestKind::Welcome => Thumb::Brand,
                };
                Prepared { card, thumb }
            })
            .collect();
        self.cards = prepared;
        self.blocks_label = match self.cards.len() {
            1 => SharedString::new_static("1 block"),
            n => format!("{n} blocks").into(),
        };
        self.file_thumbs
            .retain(|path, _| to_read.iter().any(|(wanted, _)| wanted == path));
        self.selected = selected_id
            .and_then(|id| self.cards.iter().position(|prepared| prepared.card.id == id))
            .or_else(|| self.active_index())
            .unwrap_or(0)
            .min(self.cards.len().saturating_sub(1));
        self.hovered = None;
        self.load_task = (!to_read.is_empty()).then(|| Self::read_thumbs(to_read, cx));
        cx.notify();
    }

    /// Name the workspace in the header pill.
    pub fn set_workspace(&mut self, name: SharedString, cx: &mut Context<Self>) {
        if self.workspace.as_ref().is_some_and(|(_, current)| *current == name) {
            return;
        }
        let initials: String = name.chars().take(2).collect();
        self.workspace = Some((initials.into(), name));
        cx.notify();
    }

    /// Open the overview with the active block selected and take focus.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase == Phase::Hidden {
            self.restore_focus = window.focused(cx);
        }
        self.phase = Phase::Open;
        self.generation += 1;
        self.close_task = None;
        self.hovered = None;
        self.selected = self.active_index().unwrap_or(0);
        self.reveal = true;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Play the closing animation, then stop drawing.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Open {
            return;
        }
        self.phase = Phase::Closing;
        self.generation += 1;
        self.hovered = None;
        let total = self.exit_total(cx);
        if total.is_zero() {
            self.phase = Phase::Hidden;
            cx.notify();
            return;
        }
        let generation = self.generation;
        self.close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(total).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.phase = Phase::Hidden;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Whether the overview is open (not hidden and not closing).
    pub fn is_visible(&self) -> bool {
        self.phase == Phase::Open
    }

    /// The selected block.
    pub fn selected_id(&self) -> Option<EntityId> {
        self.cards.get(self.selected).map(|prepared| prepared.card.id)
    }

    /// Move the selection to the next card, wrapping (Tab, Ctrl+Tab held).
    pub fn select_next(&mut self, cx: &mut Context<Self>) {
        let count = self.cards.len();
        if count > 0 {
            self.select((self.selected + 1) % count, cx);
        }
    }

    /// Move the selection to the previous card, wrapping (Shift+Tab).
    pub fn select_prev(&mut self, cx: &mut Context<Self>) {
        let count = self.cards.len();
        if count > 0 {
            self.select((self.selected + count - 1) % count, cx);
        }
    }

    /// Emit [`NestEvent::Open`] for the selection (↵, or releasing Ctrl in
    /// hold mode).
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_id() {
            self.restore_focus = None;
            cx.emit(NestEvent::Open(id));
        }
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix != self.selected && ix < self.cards.len() {
            self.selected = ix;
            self.reveal = true;
            cx.notify();
        }
    }

    fn active_index(&self) -> Option<usize> {
        self.cards.iter().position(|prepared| prepared.card.active)
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.restore_focus.take() {
            focus.focus(window, cx);
        }
        cx.emit(NestEvent::Dismissed);
    }

    fn exit_total(&self, cx: &App) -> Duration {
        let last = self.cards.len().saturating_sub(1);
        motion::stagger(last, cx) / 2 + motion::duration(EXIT, cx)
    }

    fn read_thumbs(files: Vec<(PathBuf, bool)>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    files
                        .into_iter()
                        .filter_map(|(path, markdown)| {
                            let text = read_head(&path)?;
                            let rows = if markdown {
                                markdown_rows(&text)
                            } else {
                                code_rows(&text)
                            };
                            Some((path, rows))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for (path, rows) in read {
                    let rows: Rc<[Row]> = rows.into();
                    for prepared in &mut this.cards {
                        if let NestKind::File(card_path) | NestKind::Markdown(card_path) = &prepared.card.kind
                            && *card_path == path
                        {
                            prepared.thumb = Thumb::Rows(rows.clone());
                        }
                    }
                    this.file_thumbs.insert(path, rows);
                }
                cx.notify();
            });
        })
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Open {
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        // Ctrl+Tab belongs to the workspace's hold-to-cycle binding.
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let count = self.cards.len();
        let cols = self.cols.max(1);
        match keystroke.key.as_str() {
            "escape" => self.dismiss(window, cx),
            "enter" => self.commit(cx),
            "tab" if modifiers.shift => self.select_prev(cx),
            "tab" => self.select_next(cx),
            "left" if self.selected > 0 => self.select(self.selected - 1, cx),
            "right" if self.selected + 1 < count => self.select(self.selected + 1, cx),
            "up" if self.selected >= cols => self.select(self.selected - cols, cx),
            "down" if self.selected / cols + 1 < count.div_ceil(cols) => {
                self.select((self.selected + cols).min(count - 1), cx)
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Keep the selected card inside the scrolled grid.
    fn reveal_selection(&mut self, grid: &Grid) {
        if !std::mem::take(&mut self.reveal) || grid.height <= grid.view_h {
            return;
        }
        let (_, top) = grid.origin(self.selected);
        let bottom = top + grid.card_h;
        let scrolled = -self.scroll.offset().y.as_f32();
        let target = if top < scrolled {
            top
        } else if bottom > scrolled + grid.view_h {
            bottom - grid.view_h
        } else {
            return;
        };
        self.scroll.set_offset(point(px(0.), px(-target)));
    }

    fn render_card(
        &self,
        ix: usize,
        prepared: &Prepared,
        grid: &Grid,
        t: &Rc<Tokens>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = &prepared.card;
        let id = card.id;
        let (x, y) = grid.origin(ix);
        let (w, h) = (grid.card_w, grid.card_h);
        let open = self.phase == Phase::Open;
        let hovered = self.hovered == Some(ix);

        let tile_bg = if card.active { t.accent_tint } else { t.raised_bg };
        let icon = kind_icon(&card.kind, t);
        let footer = h_flex()
            .flex_none()
            .h(px(FOOTER_HEIGHT))
            .px(px(12.))
            .gap(px(10.))
            .child(
                h_flex()
                    .flex_none()
                    .size(px(26.))
                    .rounded(px(6.))
                    .bg(tile_bg)
                    .justify_center()
                    .child(icon.size(px(18.))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(t.ui_size)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(t.status_size)
                            .text_color(t.text_muted)
                            .child(card.subtitle.clone()),
                    ),
            )
            .children(card.status.as_ref().map(|(label, color)| status_pill(label, *color, t)));

        let body = v_flex()
            .id(("nest-card", id))
            .absolute()
            .overflow_hidden()
            .rounded(t.radius_popover)
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.border_strong)
            .shadow(vec![t.nest_card_shadow.clone()])
            .child(render_thumb(&prepared.thumb, t))
            .child(footer);

        let body = if open {
            body.cursor_pointer()
                .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                    if *hovering {
                        this.hovered = Some(ix);
                    } else if this.hovered == Some(ix) {
                        this.hovered = None;
                    } else {
                        return;
                    }
                    cx.notify();
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.selected = ix;
                    this.restore_focus = None;
                    cx.emit(NestEvent::Open(id));
                }))
        } else {
            body
        };

        // The design's hairline is `border_strong`; hover eases it brighter.
        let (border, border_hover) = (t.border_strong, t.text_muted.opacity(0.6));
        let body = body.with_spring(
            ("nest-card-hover", id),
            SpringAnimation::new(motion::spring_move()).to(hovered),
            move |body, phase| body.border_color(phase.interpolate_clamped(border, border_hover)),
        );

        if open {
            let delay = motion::stagger(ix, cx);
            let total = delay + motion::duration(self.pop_time, cx);
            let pop_secs = self.pop_time.as_secs_f32();
            body.with_animation(("nest-card-in", id), Animation::new(total), move |body, t| {
                let progress = motion::delayed(t, delay, total);
                let settled = if progress >= 1. {
                    1.
                } else {
                    motion::spring_pop()
                        .step(SpringState::default(), 1., progress * pop_secs)
                        .position
                };
                let zoom = 1. + ENTER_ZOOM * (1. - settled);
                let alpha = ease_out_cubic((progress / FADE_SHARE).min(1.));
                body.map_element(|body| place(body, x, y, w, h, zoom).opacity(alpha))
            })
            .into_any_element()
        } else {
            let order = self.cards.len().saturating_sub(1) - ix;
            let delay = motion::stagger(order, cx) / 2;
            let total = delay + motion::duration(EXIT, cx);
            body.with_animation(("nest-card-out", id), Animation::new(total), move |body, t| {
                let progress = ease_in_quad(motion::delayed(t, delay, total));
                body.map_element(|body| {
                    place(body, x, y, w, h, 1. + EXIT_ZOOM * progress).opacity(1. - progress)
                })
            })
            .into_any_element()
        }
    }

    /// The accent ring around the selection; it springs between cards.
    fn render_ring(&self, grid: &Grid, t: &Tokens, cx: &App) -> AnyElement {
        let (x, y) = grid.origin(self.selected);
        let ring = div()
            .absolute()
            .w(px(grid.card_w))
            .h(px(grid.card_h))
            .rounded(t.radius_popover)
            .border(t.nest_card_border)
            .border_color(t.accent)
            .with_spring(
                "nest-ring-x",
                SpringAnimation::new(motion::spring_move()).to(px(x)),
                |ring, x| ring.left(x),
            )
            .with_spring(
                "nest-ring-y",
                SpringAnimation::new(motion::spring_move()).to(px(y)),
                |ring, y| ring.map_element(|ring| ring.top(y)),
            );
        if self.phase == Phase::Open {
            // Appear once the selected card has mostly landed.
            let delay = motion::stagger(self.selected, cx) + motion::duration(self.pop_time, cx).mul_f32(0.35);
            let total = delay + motion::duration(FADE, cx);
            ring.with_animation("nest-ring-in", Animation::new(total), move |ring, t| {
                let alpha = ease_out_cubic(motion::delayed(t, delay, total));
                ring.map_element(|ring| ring.map_element(|ring| ring.opacity(alpha)))
            })
            .into_any_element()
        } else {
            let total = motion::duration(EXIT, cx).mul_f32(0.6);
            ring.with_animation("nest-ring-out", Animation::new(total), |ring, t| {
                ring.map_element(|ring| ring.map_element(|ring| ring.opacity(1. - t)))
            })
            .into_any_element()
        }
    }
}

impl Render for NestView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.phase == Phase::Hidden {
            return div().into_any_element();
        }
        let t = tokens(cx);
        let viewport = window.viewport_size();
        let grid = Grid::new(self.cards.len(), viewport, &t);
        self.cols = grid.cols;
        self.reveal_selection(&grid);
        let open = self.phase == Phase::Open;

        let left = ((viewport.width.as_f32() - grid.width) / 2.).max(0.);
        let top = TOP_MARGIN + ((grid.view_h - grid.height) / 2.).max(0.);
        let view_h = grid.height.min(grid.view_h);

        let cards: Vec<AnyElement> = self
            .cards
            .iter()
            .enumerate()
            .map(|(ix, prepared)| self.render_card(ix, prepared, &grid, &t, cx))
            .collect();
        let ring = (!self.cards.is_empty()).then(|| self.render_ring(&grid, &t, cx));

        let fade = if open {
            Animation::new(motion::duration(FADE, cx))
        } else {
            Animation::new(self.exit_total(cx))
        };
        // Glass blurs the workspace behind the scrim's tint; Solid, with no
        // blur, covers it with the window background instead. The blur fades
        // with the backdrop's opacity and stops once the nest has closed.
        let backdrop = div()
            .absolute()
            .inset_0()
            .map(|backdrop| {
                if t.scrim_blur > px(0.) {
                    backdrop.backdrop_blur(t.scrim_blur)
                } else {
                    backdrop.bg(t.window_bg)
                }
            })
            .child(div().size_full().bg(t.scrim))
            .with_animation(
                if open { "nest-backdrop-in" } else { "nest-backdrop-out" },
                fade.clone(),
                move |backdrop, t| backdrop.opacity(if open { ease_out_cubic(t) } else { 1. - t }),
            );

        let switcher = self.workspace.as_ref().map(|(initials, name)| {
            h_flex()
                .p(px(5.))
                .gap(px(6.))
                .rounded(px(16.))
                .bg(t.shadow.opacity(SWITCHER_SHADE))
                .border_1()
                .border_color(t.glass_border)
                .child(
                    h_flex()
                        .gap(px(8.))
                        .pl(px(6.))
                        .pr(px(12.))
                        .py(px(6.))
                        .rounded(px(12.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.border_strong)
                        .child(
                            h_flex()
                                .flex_none()
                                .size(px(WORKSPACE_DOT))
                                .rounded(px(7.))
                                .bg(t.accent)
                                .justify_center()
                                .text_size(px(WORKSPACE_INITIALS_SIZE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.on_primary)
                                .child(initials.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(WORKSPACE_NAME_SIZE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(WORKSPACE_COUNT_SIZE))
                                .text_color(t.text_muted)
                                .child(self.blocks_label.clone()),
                        ),
                )
        });
        let header = v_flex()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(HEADER_HEIGHT))
            .pt(px(HEADER_TOP))
            .gap(px(HEADER_GAP))
            .items_center()
            .children(switcher)
            .child(
                div()
                    .text_size(px(HEADER_HINT_SIZE))
                    .text_color(t.text_muted)
                    .child("Ctrl+Tab cycles blocks"),
            )
            .with_animation(
                if open { "nest-hint-in" } else { "nest-hint-out" },
                fade.clone(),
                move |hint, t| hint.opacity(if open { ease_out_cubic(t) } else { 1. - t }),
            );

        let grid_view = div()
            .id("nest-scroll")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(grid.width))
            .h(px(view_h))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .relative()
                    .w(px(grid.width))
                    .h(px(grid.height))
                    .children(cards)
                    .children(ring),
            );

        let hint_bar = render_hint_bar(&t).with_animation(
            if open { "nest-bar-in" } else { "nest-bar-out" },
            fade,
            move |bar, t| {
                let progress = if open { ease_out_cubic(t) } else { 1. - t };
                bar.opacity(progress).top(px(10. * (1. - progress)))
            },
        );

        let pass = div()
            .id(("nest-pass", self.generation))
            .absolute()
            .inset_0()
            .child(backdrop)
            .child(header)
            .child(grid_view)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(HINT_BAR_BOTTOM))
                    .h(t.hint_bar_height)
                    .flex()
                    .justify_center()
                    .child(hint_bar),
            );

        let root = div()
            .id("dove-nest")
            .absolute()
            .inset_0()
            .font_family(t.ui_font.clone())
            .line_height(relative(LINE_HEIGHT))
            .text_color(t.text)
            .child(pass);
        if open {
            root.key_context("DoveNest")
                .track_focus(&self.focus_handle)
                .occlude()
                .on_key_down(cx.listener(Self::on_key))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| this.dismiss(window, cx)),
                )
                .into_any_element()
        } else {
            root.into_any_element()
        }
    }
}

/// Position a card zoomed about its centre by `zoom`.
fn place<E: Styled>(element: E, x: f32, y: f32, w: f32, h: f32, zoom: f32) -> E {
    let grow = zoom - 1.;
    element
        .left(px(x - w * grow / 2.))
        .top(px(y - h * grow / 2.))
        .w(px(w * zoom))
        .h(px(h * zoom))
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1. - t.clamp(0., 1.);
    1. - inv * inv * inv
}

fn ease_in_quad(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t
}

fn kind_icon(kind: &NestKind, t: &Tokens) -> Icon {
    match kind {
        NestKind::File(path) | NestKind::Markdown(path) => file_icon(path, t.text_secondary, t),
        NestKind::Terminal => Icon::new(IconName::SquareTerminal).text_color(t.text_secondary),
        NestKind::Git => Icon::new(IconName::GitBranch).text_color(t.text_secondary),
        NestKind::Explorer => Icon::new(IconName::FolderTree).text_color(t.text_secondary),
        NestKind::Welcome => Icon::new(IconName::House).text_color(t.text_secondary),
        NestKind::Agent => Icon::new(IconName::Bot).text_color(t.text_secondary),
        NestKind::Build => Icon::new(IconName::Hammer).text_color(t.text_secondary),
        NestKind::Problems => Icon::new(IconName::CircleAlert).text_color(t.text_secondary),
        NestKind::Tests => Icon::new(IconName::FlaskConical).text_color(t.text_secondary),
    }
}

fn status_pill(label: &SharedString, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .px(px(8.))
        .py(px(2.))
        .rounded_full()
        .bg(color.opacity(0.133))
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(
            div()
                .text_size(t.chip_size)
                .text_color(color)
                .child(label.clone()),
        )
}

fn render_thumb(thumb: &Thumb, t: &Tokens) -> Div {
    let area = v_flex()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .p(px(THUMB_PADDING))
        .bg(t.shadow.opacity(0.3));
    match thumb {
        Thumb::Pending => area,
        Thumb::Brand => area
            .items_center()
            .justify_center()
            .gap(px(14.))
            .child(img(t.brand_mark).w(px(40.)).h(px(38.)).opacity(0.85))
            .child(bar(108., BAR_HEIGHT, t.text))
            .child(bar(150., BAR_HEIGHT, t.text_secondary)),
        Thumb::Rows(rows) => area.gap(px(ROW_GAP)).children(rows.iter().map(|row| render_row(row, t))),
    }
}

fn render_row(row: &Row, t: &Tokens) -> Div {
    if row.bars.is_empty() && !row.cursor && matches!(row.lead, Lead::None) {
        return div().flex_none().h(px(0.));
    }
    let lead = match row.lead {
        Lead::None => None,
        Lead::Check(done) => Some(if done {
            div().flex_none().size(px(9.)).rounded(px(2.)).bg(t.accent)
        } else {
            div()
                .flex_none()
                .size(px(9.))
                .rounded(px(2.))
                .border_1()
                .border_color(t.text_muted)
        }),
        Lead::Dot(ink) => Some(div().flex_none().size(px(6.)).rounded_full().bg(ink.color(t))),
        Lead::Square(ink) => Some(
            div()
                .flex_none()
                .size(px(9.))
                .rounded(px(2.))
                .bg(ink.color(t).opacity(0.55)),
        ),
    };
    h_flex()
        .flex_none()
        .gap(px(BAR_GAP))
        .pl(px(row.indent))
        .children(lead)
        .children(row.bars.iter().map(|&(width, ink)| bar(width, row.height, ink.color(t))))
        .when(row.cursor, |line| line.child(div().flex_none().w(px(6.)).h(px(10.)).bg(t.text)))
}

fn bar(width: f32, height: f32, color: Hsla) -> Div {
    div()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .rounded(px(height / 2.))
        .bg(color)
}

/// The glass bar of key hints under the grid: 500 wide, its hints centred.
fn render_hint_bar(t: &Tokens) -> Div {
    let label = |text: &'static str| div().text_size(t.row_size).text_color(t.text_secondary).child(text);
    h_flex()
        .relative()
        .w(px(HINT_BAR_WIDTH))
        .h(t.hint_bar_height)
        .justify_center()
        .gap(px(8.))
        .rounded(t.radius_popover)
        .backdrop_blur(t.glass_blur)
        .bg({
            let mut glass = t.glass_bg;
            glass.a = glass.a.max(HINT_BAR_ALPHA);
            glass
        })
        .border_1()
        .border_color(t.glass_border)
        // `0 10 30` black at 40%: the theme's shadow colour (50% in Dusk).
        .shadow(vec![BoxShadow {
            color: t.shadow.opacity(0.8),
            offset: point(px(0.), px(10.)),
            blur_radius: px(30.),
            spread_radius: px(0.),
            inset: false,
        }])
        .child(kbd(t).child("↵"))
        .child(label("open"))
        .child(div().w(px(8.)))
        .child(kbd(t).child("Tab"))
        .child(label("next"))
        .child(div().w(px(8.)))
        .child(kbd(t).child("Esc"))
        .child(label("back"))
}

/// A key chip.
fn kbd(t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .text_color(t.text_secondary)
}

/// The first [`READ_BYTES`] of a file as text, or `None` if it can't be read
/// or is binary.
fn read_head(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buffer = vec![0; READ_BYTES];
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(_) => return None,
        }
    }
    buffer.truncate(filled);
    if buffer.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buffer).into_owned())
}

const KEYWORDS: &[&str] = &[
    "as", "async", "auto", "await", "break", "case", "class", "const", "continue", "crate", "def",
    "default", "defer", "do", "dyn", "elif", "else", "enum", "export", "extern", "false", "fn", "for",
    "from", "func", "function", "go", "if", "impl", "import", "in", "interface", "let", "loop", "match",
    "mod", "move", "mut", "namespace", "new", "nil", "null", "package", "pub", "public", "private",
    "ref", "return", "self", "Self", "static", "struct", "super", "switch", "template", "trait",
    "true", "type", "typedef", "typename", "union", "unsafe", "use", "using", "var", "void", "where",
    "while", "yield",
];

/// Schematic of source code: each run of same-kind words becomes one bar.
fn code_rows(text: &str) -> Vec<Row> {
    let mut rows = Vec::with_capacity(MAX_ROWS);
    let mut in_block_comment = false;
    for line in text.lines() {
        if rows.len() >= MAX_ROWS {
            break;
        }
        let columns: usize = line
            .chars()
            .take_while(|c| c.is_whitespace())
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum();
        let indent = (columns as f32 * CHAR_WIDTH).min(LINE_WIDTH / 2.);
        let body = line.trim();
        if body.is_empty() {
            rows.push(Row::blank());
            continue;
        }
        let room = LINE_WIDTH - indent;
        let whole = |ink| Row::bars(indent, vec![(width_of(body.chars().count()).min(room), ink)]);
        if in_block_comment {
            in_block_comment = !body.contains("*/");
            rows.push(whole(Ink::Comment));
            continue;
        }
        if body.starts_with("/*") {
            in_block_comment = !body.contains("*/");
            rows.push(whole(Ink::Comment));
            continue;
        }
        if body.starts_with("//") || body.starts_with("--") || body.starts_with(";;") {
            rows.push(whole(Ink::Comment));
            continue;
        }
        if body.starts_with("#[") || body.starts_with("#![") || body.starts_with('@') {
            rows.push(whole(Ink::Type));
            continue;
        }
        if body.starts_with('#') && !is_preprocessor(body) {
            rows.push(whole(Ink::Comment));
            continue;
        }
        rows.push(Row::bars(indent, code_bars(body, room)));
    }
    rows
}

fn is_preprocessor(line: &str) -> bool {
    ["#include", "#define", "#if", "#endif", "#else", "#pragma", "#undef", "#elif"]
        .iter()
        .any(|directive| line.starts_with(directive))
}

fn code_bars(body: &str, room: f32) -> Vec<(f32, Ink)> {
    let mut bars: Vec<(f32, Ink)> = Vec::new();
    let mut used = 0.;
    let mut in_string = false;
    for word in body.split_whitespace() {
        let ink = if in_string {
            in_string = !closes_string(word);
            Ink::String
        } else if word.starts_with("//") || (word.starts_with('#') && !bars.is_empty()) {
            // A trailing comment takes the rest of the line. `word` is a
            // slice of `body`, so its offset is exact.
            let start = word.as_ptr() as usize - body.as_ptr() as usize;
            let rest = body[start..].chars().count();
            push_bar(&mut bars, &mut used, room, width_of(rest), Ink::Comment);
            break;
        } else {
            let (ink, opens) = classify(word);
            in_string = opens;
            ink
        };
        let width = width_of(word.chars().count());
        if let Some(last) = bars.last_mut()
            && matches_ink(last.1, ink)
        {
            let grown = (last.0 + CHAR_WIDTH + width).min(last.0 + room - used);
            used += grown - last.0;
            last.0 = grown;
        } else {
            push_bar(&mut bars, &mut used, room, width, ink);
        }
        if used >= room {
            break;
        }
    }
    bars
}

fn push_bar(bars: &mut Vec<(f32, Ink)>, used: &mut f32, room: f32, width: f32, ink: Ink) {
    let gap = if bars.is_empty() { 0. } else { BAR_GAP };
    let width = width.min(room - *used - gap);
    if width >= BAR_HEIGHT {
        bars.push((width, ink));
        *used += gap + width;
    } else {
        *used = room;
    }
}

fn matches_ink(a: Ink, b: Ink) -> bool {
    std::mem::discriminant(&a) == std::mem::discriminant(&b)
}

fn width_of(chars: usize) -> f32 {
    (chars as f32 * CHAR_WIDTH).max(BAR_HEIGHT)
}

fn closes_string(word: &str) -> bool {
    let trimmed = word.trim_end_matches(|c: char| matches!(c, ',' | ';' | ')' | ']' | '}' | '.'));
    trimmed.ends_with('"') || trimmed.ends_with('\'') || trimmed.ends_with('`')
}

/// A word's ink, and whether it opens a string that continues past it.
fn classify(word: &str) -> (Ink, bool) {
    if word.starts_with('[') && word.ends_with(']') {
        return (Ink::Keyword, false);
    }
    let core = word.trim_start_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '"' | '\'' | '`')));
    let Some(first) = core.chars().next() else {
        return (Ink::Punctuation, false);
    };
    if matches!(first, '"' | '\'' | '`') {
        let rest = &core[1..];
        let closed = rest.contains(first);
        return (Ink::String, !closed);
    }
    if first.is_ascii_digit() {
        return (Ink::Number, false);
    }
    let ident_len = core
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(core.len());
    let ident = &core[..ident_len];
    if KEYWORDS.contains(&ident) {
        return (Ink::Keyword, false);
    }
    if core.contains('(') {
        return (Ink::Function, false);
    }
    if first.is_uppercase() {
        return (Ink::Type, false);
    }
    (Ink::Text, false)
}

/// Schematic of markdown: headings, task lists, bullets and wrapped prose.
fn markdown_rows(text: &str) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::with_capacity(MAX_ROWS);
    let mut in_fence = false;
    for line in text.lines() {
        if rows.len() >= MAX_ROWS {
            break;
        }
        let body = line.trim();
        if body.starts_with("```") || body.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            let width = width_of(body.chars().count()).min(LINE_WIDTH - 10.);
            rows.push(Row::bars(10., vec![(width, Ink::Punctuation)]));
            continue;
        }
        if body.is_empty() {
            if rows.last().is_some_and(|row| !row.bars.is_empty()) {
                rows.push(Row::blank());
            }
            continue;
        }
        let level = body.chars().take_while(|&c| c == '#').count();
        if level > 0 && body[level..].starts_with(' ') {
            let chars = body[level..].trim().chars().count();
            let height = if level == 1 { 11. } else { 8. };
            let width = (chars as f32 * if level == 1 { 6. } else { 4.5 }).clamp(24., LINE_WIDTH);
            rows.push(Row {
                height,
                ..Row::bars(0., vec![(width, Ink::Title)])
            });
            continue;
        }
        let task = ["- [x] ", "- [X] ", "* [x] ", "* [X] ", "- [ ] ", "* [ ] "]
            .iter()
            .find(|prefix| body.starts_with(**prefix));
        if let Some(prefix) = task {
            let done = !prefix.contains("[ ]");
            let width = width_of(body[prefix.len()..].chars().count()).min(LINE_WIDTH - 15.);
            rows.push(Row::lead(0., Lead::Check(done), vec![(width, Ink::Text)]));
            continue;
        }
        let bullet = ["- ", "* ", "+ "].iter().any(|prefix| body.starts_with(prefix))
            || body.split_once(". ").is_some_and(|(number, _)| {
                !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
            });
        if bullet {
            let content = body.split_once(' ').map_or(body, |(_, rest)| rest);
            let width = width_of(content.chars().count()).min(LINE_WIDTH - 12.);
            rows.push(Row::lead(0., Lead::Dot(Ink::Accent), vec![(width, Ink::Text)]));
            continue;
        }
        let (indent, ink, content) = match body.strip_prefix('>') {
            Some(quote) => (10., Ink::Comment, quote.trim()),
            None => (0., Ink::Text, body),
        };
        let mut remaining = width_of(content.chars().count());
        let room = LINE_WIDTH - indent;
        while remaining > 0. && rows.len() < MAX_ROWS {
            let width = remaining.min(room);
            rows.push(Row::bars(indent, vec![(width, ink)]));
            remaining -= room;
        }
    }
    rows
}
