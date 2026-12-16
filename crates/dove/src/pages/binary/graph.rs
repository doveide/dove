//! A function as its control-flow graph (frame A5, the Graph mode of a
//! function document): its basic blocks as cards joined by the jumps
//! taken (green), not taken (red) and always taken (grey), the selected
//! block lit, the legend and the zoom box at the bottom. The document's
//! chrome draws the header ("17 blocks · 1 selected"):
//! [`GraphView::block_count`] and [`GraphView::selected_blocks`] feed it,
//! [`GraphView::status`] the status bar ("Block 1 of 17 · 0x14000ca10").
//!
//! The graph is the one the decompiler saved: `decompile` names its pin
//! (`graph_artifact_id`) and `read_pinned_function` reads it, every page.
//! What an edge is, which C lines a block is ([`lines`]) and how the cards
//! sit ([`layout`]) are worked out here.
//!
//! Beside it, the function's C follows the graph ([`link`]): the selected
//! block's lines lit, a click on a line selects its block.
//!
//! Mouse: a click selects a block, a drag pans, the wheel scrolls, Ctrl and
//! the wheel zoom. Keys: arrows move between blocks, Enter follows the
//! selected block's call, Tab shows the C, Ctrl = / Ctrl - / Ctrl 0 zoom.

mod card;
mod layout;
mod lines;
mod sync;

use std::{cell::Cell, collections::HashSet, rc::Rc};

use dove_binary::wire::{
    self, BinaryRef,
    decompile::{Decompilation, Decompile, Evidence},
    graph::{EdgeKind, Flow, FunctionGraph, GraphInstruction, GraphPage, ReadPinnedFunction},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::{
    card::Row,
    layout::{Card, Layout, Link, Point as At},
    lines::BlockLines,
};
use super::{
    CodeView,
    assembly::format::{self, Run, Shown},
    code::{CodeEvent, Decoration, Source, fetch},
};
use crate::{
    binary::session::{BinaryKey, BinarySession, Place, SessionEvent},
    theme::{Tokens, tokens, with_alpha},
};

pub use sync::link;

/// The zoom steps of − and +.
const ZOOMS: [f32; 13] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2.];
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 2.;
/// The graph's distance from the canvas's top at first, and from its left
/// when it is wider than the canvas.
const TOP: f32 = 24.;
const LEFT: f32 = 40.;
/// The canvas's bottom that the legend and the zoom box keep.
const BOTTOM: f32 = 78.;
/// The fold chip's distance under the last rank it keeps.
const FOLD_GAP: f32 = 26.;
const FOLD_HEIGHT: f32 = 24.;
/// The code font's advance at 11.5 px, and the UI font's at the card's
/// small sizes, for a card's width.
const MONO_ADVANCE: f32 = 6.9;
const NOTE_ADVANCE: f32 = 5.3;
const COUNT_ADVANCE: f32 = 4.8;
/// The mnemonic column.
const MNEMONIC: f32 = 46.;
/// Cards are at least this wide (the entry's wider), and at most.
const CARD_MIN: f32 = 250.;
const ENTRY_MIN: f32 = 300.;
const CARD_MAX: f32 = 560.;

enum Load {
    /// Waiting for the binary, the decompiler's pin or the pages.
    Reading,
    Failed(SharedString),
    Ready,
}

/// Where the graph is drawn: `pan` is where its origin lands in the
/// canvas, in px.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
}

impl View {
    fn screen(&self, at: At) -> (f32, f32) {
        (self.pan_x + at.x * self.zoom, self.pan_y + at.y * self.zoom)
    }

    fn graph(&self, x: f32, y: f32) -> At {
        At { x: (x - self.pan_x) / self.zoom, y: (y - self.pan_y) / self.zoom }
    }

    /// The same view at `zoom`, `anchor` (canvas px) staying put.
    fn zoomed(&self, zoom: f32, anchor: (f32, f32)) -> View {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let scale = zoom / self.zoom;
        View { zoom, pan_x: anchor.0 - (anchor.0 - self.pan_x) * scale, pan_y: anchor.1 - (anchor.1 - self.pan_y) * scale }
    }
}

pub struct GraphView {
    session: Entity<BinarySession>,
    key: BinaryKey,
    /// The function's start.
    address: u64,
    focus_handle: FocusHandle,
    load: Load,
    graph: FunctionGraph,
    /// The decompiler's name for the function.
    name: Option<SharedString>,
    /// Per block, per instruction: its runs as shown.
    texts: Vec<Vec<Vec<(Run, String)>>>,
    /// Per block: a branch reaches it (its title is `loc_…`).
    jumped: Vec<bool>,
    /// Cards whose folded rows show.
    open: HashSet<usize>,
    rows: Vec<Vec<Row>>,
    layout: Layout,
    selected: Option<usize>,
    /// The first rank folded under "N more blocks", until opened.
    fold: Option<usize>,
    view: View,
    /// The canvas size the view was placed for: placed again when the
    /// canvas changes size (a split opening beside it), until you move it.
    placed: Option<Size<Pixels>>,
    /// You panned or zoomed: the view stays where you left it.
    moved: bool,
    canvas: Rc<Cell<Bounds<Pixels>>>,
    drag: Option<(Point<Pixels>, View)>,
    /// The C beside it ([`link`]), and its lines per block.
    code: Option<WeakEntity<CodeView>>,
    block_lines: Vec<BlockLines>,
    /// The address the C selected, so the session's echo of it doesn't
    /// move the selection to the block holding that address.
    from_code: Option<u64>,
    task: Option<Task<()>>,
    _code_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl GraphView {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, address: u64, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(&session, move |this: &mut Self, _, event: &SessionEvent, cx| match *event {
            SessionEvent::Ready(at) if at == key => this.fetch(cx),
            SessionEvent::Selected(at) | SessionEvent::Navigated(at) if at == key => this.follow_session(cx),
            _ => {}
        })];
        let mut this = Self {
            session,
            key,
            address,
            focus_handle: cx.focus_handle(),
            load: Load::Reading,
            graph: FunctionGraph::new(address),
            name: None,
            texts: Vec::new(),
            jumped: Vec::new(),
            open: HashSet::new(),
            rows: Vec::new(),
            layout: Layout::default(),
            selected: None,
            fold: None,
            view: View { zoom: 1., pan_x: 0., pan_y: 0. },
            placed: None,
            moved: false,
            canvas: Rc::new(Cell::new(Bounds::default())),
            drag: None,
            code: None,
            block_lines: Vec::new(),
            from_code: None,
            task: None,
            _code_subscription: None,
            _subscriptions: subscriptions,
        };
        this.fetch(cx);
        this
    }

    /// How many blocks the function has, once the graph is read.
    pub fn block_count(&self) -> Option<usize> {
        matches!(self.load, Load::Ready).then_some(self.graph.block_count)
    }

    /// How many blocks are selected, for the header's "· 1 selected".
    pub fn selected_blocks(&self) -> Option<usize> {
        self.selected.map(|_| 1)
    }

    /// The status bar's place words: "Block 1 of 17 · 0x14000ca10".
    pub fn status(&self) -> Option<SharedString> {
        let index = self.selected?;
        let block = self.graph.blocks.get(index)?;
        Some(format!("Block {} of {} · {}", index + 1, self.graph.block_count, wire::hex(block.start)).into())
    }

    /// The sync bar's words for the selected block.
    pub fn sync_words(&self) -> Option<String> {
        let index = self.selected?;
        Some(lines::sync_words(index + 1, self.block_lines.get(index)?))
    }

    fn function_name(&self, cx: &App) -> SharedString {
        let linked = self.code.as_ref().and_then(WeakEntity::upgrade).and_then(|code| code.read(cx).summary()?.name);
        let place = self
            .session
            .read(cx)
            .get(self.key)
            .and_then(|binary| binary.place.as_ref().filter(|place| place.function == Some(self.address))?.name.clone());
        linked.or_else(|| self.name.clone()).or(place).unwrap_or_else(|| format!("sub_{:x}", self.address).into())
    }

    /// Ask for the decompiler's pin of the graph, then read every page.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        if self.task.is_some() {
            return;
        }
        let Some((client, binary_id)) = self
            .session
            .read(cx)
            .get(self.key)
            .filter(|binary| binary.is_ready())
            .and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        self.load = Load::Reading;
        let address = self.address;
        let executor = cx.background_executor().clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            // The pin only: the C itself is the code view's to read.
            let mut request = Decompile::new(BinaryRef::Id(binary_id.clone()), address);
            request.evidence = Evidence::Lines;
            request.max_bytes = 1024;
            let outcome = match fetch::call(&client, "decompile", request.arguments(), &executor, |_| {}).await {
                Ok(reply) => {
                    let decompilation = Decompilation::parse(&reply);
                    let name = decompilation.annotated_name.clone().or(decompilation.name.clone());
                    match decompilation.graph_artifact_id {
                        Some(pin) => Ok((pin, name)),
                        None => Err(SharedString::from(
                            decompilation.message.unwrap_or_else(|| "Dove found no graph for this function.".into()),
                        )),
                    }
                }
                Err(message) => Err(message),
            };
            let (pin, name) = match outcome {
                Ok(found) => found,
                Err(message) => {
                    let _ = this.update(cx, |this, cx| this.failed(message, cx));
                    return;
                }
            };
            let mut graph = FunctionGraph::new(address);
            let mut offset = Some(0);
            while let Some(at) = offset {
                let arguments =
                    ReadPinnedFunction { binary_id: binary_id.clone(), address, artifact_id: pin.clone(), offset: at }.arguments();
                let page = fetch::call(&client, "read_pinned_function", arguments, &executor, |_| {})
                    .await
                    .and_then(|reply| GraphPage::parse(&reply).map_err(SharedString::from));
                match page.and_then(|page| graph.append(page).map_err(SharedString::from)) {
                    Ok(next) => offset = next,
                    Err(message) => {
                        let _ = this.update(cx, |this, cx| this.failed(message, cx));
                        return;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| this.loaded(graph, name.map(SharedString::from), cx));
        }));
        cx.notify();
    }

    fn failed(&mut self, message: SharedString, cx: &mut Context<Self>) {
        self.load = Load::Failed(message);
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.task = None;
        self.fetch(cx);
    }

    fn loaded(&mut self, graph: FunctionGraph, name: Option<SharedString>, cx: &mut Context<Self>) {
        self.name = name;
        let x64 = graph.architecture.as_deref() == Some("x86_64");
        let entry_name = self.function_name(cx).to_string();
        let entry = graph.entry;
        let label = |address: u64| (address == entry).then(|| entry_name.clone());
        self.texts = graph
            .blocks
            .iter()
            .map(|block| block.instructions.iter().map(|instruction| shown_runs(instruction, x64, &label)).collect())
            .collect();
        self.jumped = graph.blocks.iter().map(|block| card::jumped_to(&graph.blocks, block.start)).collect();
        self.graph = graph;
        self.load = Load::Ready;
        self.selected = self.session_block(cx).or((!self.graph.blocks.is_empty()).then_some(0));
        self.relayout();
        self.placed = None;
        self.moved = false;
        self.remap(cx);
        self.decorate(true, cx);
        cx.notify();
    }

    /// Rows, sizes and the layout, after the graph or an open card changed.
    fn relayout(&mut self) {
        let entry_index = self.graph.block_starting(self.graph.entry);
        let entry_name = self.name.clone().unwrap_or_default();
        self.rows = self
            .graph
            .blocks
            .iter()
            .enumerate()
            .map(|(index, block)| card::rows(block, Some(index) == entry_index, self.open.contains(&index), &call_name))
            .collect();
        let cards: Vec<Card> = (0..self.graph.blocks.len())
            .map(|index| {
                let rows = self.rows[index].len().max(1);
                let entry = Some(index) == entry_index;
                let title = card::title(&self.graph.blocks[index], entry.then_some(entry_name.as_str()), self.jumped[index]);
                Card { width: self.card_width(index, &title, entry), height: card::height(rows), branch_y: card::last_row_middle(rows) }
            })
            .collect();
        let mut links = Vec::new();
        for (from, block) in self.graph.blocks.iter().enumerate() {
            for (to, kind) in block.exits() {
                if let Some(to) = self.graph.block_starting(to) {
                    links.push(Link { from, to, kind });
                }
            }
        }
        self.layout = layout::layout(&cards, &links, entry_index.unwrap_or_default());
    }

    /// A card wide enough for its rows, by the fonts' advances.
    fn card_width(&self, index: usize, title: &str, entry: bool) -> f32 {
        let count = card::count_words(self.graph.blocks[index].instructions.len());
        let head = title.chars().count() as f32 * MONO_ADVANCE + 26. + count.chars().count() as f32 * COUNT_ADVANCE;
        let rows = self.rows[index].iter().map(|row| match row {
            Row::Instruction(at) => {
                let runs = &self.texts[index][*at];
                let mnemonic = runs.first().map_or(0, |(_, text)| text.chars().count()) as f32 * MONO_ADVANCE;
                let operands: usize = runs.iter().skip(2).map(|(_, text)| text.chars().count()).sum();
                mnemonic.max(MNEMONIC) + operands as f32 * MONO_ADVANCE
            }
            Row::More { count, words } => Row::more_label(*count, words).chars().count() as f32 * NOTE_ADVANCE,
        });
        let content = rows.fold(head, f32::max) + 20.;
        content.clamp(if entry { ENTRY_MIN } else { CARD_MIN }, CARD_MAX)
    }

    /// The block holding the session's selected address in this function.
    fn session_block(&self, cx: &App) -> Option<usize> {
        let binary = self.session.read(cx).get(self.key)?;
        let place = binary.place.as_ref().filter(|place| place.function == Some(self.address))?;
        self.graph.block_holding(place.address?)
    }

    fn follow_session(&mut self, cx: &mut Context<Self>) {
        let address = self.session.read(cx).get(self.key).and_then(|binary| binary.place.as_ref()?.address);
        if address.is_some() && address == self.from_code.take() {
            return;
        }
        if let Some(block) = self.session_block(cx)
            && self.selected != Some(block)
        {
            self.selected = Some(block);
            self.decorate(true, cx);
            cx.notify();
        }
    }

    /// Select `index` and tell the session (the status bar, the C).
    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(block) = self.graph.blocks.get(index) else {
            return;
        };
        let start = block.start;
        self.selected = Some(index);
        self.reveal(index);
        self.decorate(true, cx);
        let key = self.key;
        self.session.update(cx, |session, cx| session.select(key, start, cx));
        cx.notify();
    }

    /// Pan so card `index` is in view (a fold over it opens).
    fn reveal(&mut self, index: usize) {
        if self.fold.is_some_and(|fold| self.layout.ranks.get(index).is_some_and(|rank| *rank >= fold)) {
            self.fold = None;
        }
        let Some(card) = self.layout.cards.get(index) else {
            return;
        };
        let size = self.canvas.get().size;
        let (width, height) = (f32::from(size.width), f32::from(size.height) - BOTTOM);
        // Not placed yet: placing reveals the selected card.
        if self.placed.is_none() || width <= 1. {
            return;
        }
        let (left, top) = self.view.screen(At { x: card.x, y: card.y });
        let (right, bottom) = self.view.screen(At { x: card.right(), y: card.bottom() });
        if left < 0. || right > width {
            self.view.pan_x += width / 2. - (left + right) / 2.;
        }
        if top < 0. || bottom > height {
            self.view.pan_y += TOP - top;
        }
    }

    // ---- The C beside it ----

    fn link_code(&mut self, code: &Entity<CodeView>, cx: &mut Context<Self>) {
        self.code = Some(code.downgrade());
        self._code_subscription = Some(cx.subscribe(code, |this: &mut Self, _, event: &CodeEvent, cx| match event {
            CodeEvent::Loaded => {
                this.remap(cx);
                this.decorate(false, cx);
                cx.notify();
            }
            CodeEvent::LineSelected { line, address } => this.select_line(*line, *address, cx),
        }));
        code.update(cx, |code, cx| {
            code.set_show_addresses(false, cx);
            code.set_hunk_bar(false, cx);
        });
        self.remap(cx);
        self.decorate(true, cx);
    }

    /// Whether the C shows each line's address.
    fn show_addresses(&self, on: bool, cx: &mut App) {
        if let Some(code) = self.code.as_ref().and_then(WeakEntity::upgrade) {
            code.update(cx, |code, cx| code.set_show_addresses(on, cx));
        }
    }

    fn remap(&mut self, cx: &App) {
        let Some(code) = self.code.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        self.block_lines = lines::map(&self.graph.blocks, code.read(cx).lines());
    }

    /// A line of the C was selected: its block is.
    fn select_line(&mut self, line: usize, address: Option<u64>, cx: &mut Context<Self>) {
        self.from_code = address;
        let block = self.block_lines.iter().position(|found| found.lines.contains(&line));
        if let Some(block) = block.or_else(|| self.graph.block_holding(address?))
            && self.selected != Some(block)
        {
            self.selected = Some(block);
            self.reveal(block);
            self.decorate(false, cx);
            cx.notify();
        }
    }

    /// Light the selected block's lines in the C; `scroll` brings them in.
    fn decorate(&self, scroll: bool, cx: &mut Context<Self>) {
        let Some(code) = self.code.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let t = tokens(cx);
        let found = self.selected.and_then(|index| self.block_lines.get(index)).cloned().unwrap_or_default();
        let decorations = found
            .lines
            .iter()
            .map(|&line| {
                let strength = if found.branch == Some(line) { 0x29 } else { 0x12 };
                Decoration::line(line).background(with_alpha(t.blue, strength))
            })
            .collect();
        let first = found.lines.first().copied();
        code.update(cx, |code, cx| {
            code.set_decorations(Source::Graph, decorations, cx);
            if scroll && let Some(line) = first {
                code.scroll_to_line(line, cx);
            }
        });
    }

    // ---- Moving around ----

    /// The selected block's first call to a function of this binary.
    fn follow_call(&mut self, cx: &mut Context<Self>) {
        let Some(block) = self.selected.and_then(|index| self.graph.blocks.get(index)) else {
            return;
        };
        let Some(target) = block.instructions.iter().find(|instruction| instruction.flow == Flow::Call).and_then(GraphInstruction::target)
        else {
            return;
        };
        let key = self.key;
        self.session.update(cx, |session, cx| {
            session.navigate(key, Place { function: Some(target), address: Some(target), name: None }, cx);
        });
    }

    /// The next block down, up, left or right of the selected one.
    fn step(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(from) = self.selected else {
            if !self.graph.blocks.is_empty() {
                self.select(0, cx);
            }
            return;
        };
        let here = self.layout.cards[from];
        let (cx0, cy0) = (here.center_x(), here.y);
        let candidates = self.layout.cards.iter().enumerate().filter(|(index, _)| *index != from && self.shown(*index));
        let best = match key {
            "down" | "up" => {
                let down = key == "down";
                candidates
                    .filter(|(_, card)| if down { card.y > cy0 } else { card.y < cy0 })
                    .min_by(|(_, a), (_, b)| {
                        let score = |card: &layout::Rect| (card.y - cy0).abs() * 4. + (card.center_x() - cx0).abs();
                        score(a).total_cmp(&score(b))
                    })
                    .map(|(index, _)| index)
            }
            _ => {
                let right = key == "right";
                candidates
                    .filter(|(_, card)| if right { card.center_x() > cx0 } else { card.center_x() < cx0 })
                    .min_by(|(_, a), (_, b)| {
                        let score = |card: &layout::Rect| (card.center_x() - cx0).abs() + (card.y - cy0).abs() * 4.;
                        score(a).total_cmp(&score(b))
                    })
                    .map(|(index, _)| index)
            }
        };
        if let Some(index) = best {
            self.select(index, cx);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let secondary = modifiers.secondary(cx);
        match keystroke.key.as_str() {
            "tab" if !modifiers.modified() => window.dispatch_action(Box::new(super::ShowCode), cx),
            "enter" if !modifiers.modified() => self.follow_call(cx),
            "up" | "down" | "left" | "right" if !modifiers.modified() => self.step(&keystroke.key, cx),
            "=" | "+" if secondary => self.zoom_step(1, cx),
            "-" if secondary => self.zoom_step(-1, cx),
            "0" if secondary => self.zoom_to(1., cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    // ---- Zoom and pan ----

    fn centre(&self) -> (f32, f32) {
        let size = self.canvas.get().size;
        (f32::from(size.width) / 2., f32::from(size.height) / 2.)
    }

    fn zoom_step(&mut self, direction: i32, cx: &mut Context<Self>) {
        let zoom = self.view.zoom;
        let next = if direction > 0 {
            ZOOMS.iter().copied().find(|step| *step > zoom + 0.001).unwrap_or(MAX_ZOOM)
        } else {
            ZOOMS.iter().rev().copied().find(|step| *step < zoom - 0.001).unwrap_or(ZOOMS[0])
        };
        self.zoom_to(next, cx);
    }

    fn zoom_to(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.view = self.view.zoomed(zoom, self.centre());
        self.moved = true;
        cx.notify();
    }

    /// Every block, as large as fits (no larger than 100%).
    fn fit(&mut self, cx: &mut Context<Self>) {
        self.fold = None;
        let size = self.canvas.get().size;
        let (width, height) = (f32::from(size.width), f32::from(size.height));
        let bounds = self.layout.bounds;
        let zoom = ((width - 2. * TOP) / bounds.w.max(1.)).min((height - TOP - BOTTOM) / bounds.h.max(1.)).clamp(MIN_ZOOM, 1.);
        self.view = View { zoom, pan_x: (width - bounds.w * zoom) / 2. - bounds.x * zoom, pan_y: TOP - bounds.y * zoom };
        self.moved = true;
        cx.notify();
    }

    /// The first view: 100%, the graph centred under the top, the ranks
    /// that don't fit folded into "N more blocks".
    fn place(&mut self, size: Size<Pixels>) {
        let (width, height) = (f32::from(size.width), f32::from(size.height));
        let bounds = self.layout.bounds;
        // Centred when it fits; else from the left margin, where the
        // fall-through path runs (frame A5: the cards at 40).
        let pan_x = if bounds.w <= width - 2. * LEFT { (width - bounds.w) / 2. - bounds.x } else { LEFT - bounds.x };
        self.view = View { zoom: 1., pan_x, pan_y: TOP - bounds.y };
        // Ranks fit while the fold chip under them clears the legend.
        let room = height - BOTTOM - FOLD_GAP - FOLD_HEIGHT - TOP + bounds.y;
        self.fold = self.layout.rank_bottom.iter().position(|bottom| *bottom > room).filter(|rank| *rank > 0);
        self.placed = Some(size);
    }

    /// Card `index` is drawn (not folded away).
    fn shown(&self, index: usize) -> bool {
        self.fold.is_none_or(|fold| self.layout.ranks[index] < fold)
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if event.modifiers.secondary(cx) {
            let origin = self.canvas.get().origin;
            let anchor = (f32::from(event.position.x - origin.x), f32::from(event.position.y - origin.y));
            self.view = self.view.zoomed(self.view.zoom * (dy / 400.).exp(), anchor);
        } else if event.modifiers.shift && dx == 0. {
            self.view.pan_x += dy;
        } else {
            self.view.pan_x += dx;
            self.view.pan_y += dy;
        }
        self.moved = true;
        cx.stop_propagation();
        cx.notify();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        let origin = self.canvas.get().origin;
        let at = self.view.graph(f32::from(event.position.x - origin.x), f32::from(event.position.y - origin.y));
        match self.layout.hit(at).filter(|index| self.shown(*index)) {
            Some(index) => self.select(index, cx),
            None => self.drag = Some((event.position, self.view)),
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((start, view)) = self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        self.view.pan_x = view.pan_x + f32::from(event.position.x - start.x);
        self.view.pan_y = view.pan_y + f32::from(event.position.y - start.y);
        self.moved = true;
        cx.notify();
    }

    // ---- Drawing ----

    fn render_card(&self, index: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let z = self.view.zoom;
        let rect = self.layout.cards[index];
        let (left, top) = self.view.screen(At { x: rect.x, y: rect.y });
        let block = &self.graph.blocks[index];
        let entry = block.start == self.graph.entry;
        let selected = self.selected == Some(index);
        let entry_name = self.function_name(cx);
        let title = card::title(block, entry.then_some(entry_name.as_ref()), self.jumped[index]);
        let mono = t.mono_font.clone();
        let rows = self.rows[index].iter().enumerate().map(|(slot, row)| match row {
            Row::Instruction(at) => {
                let runs = &self.texts[index][*at];
                let (mnemonic, rest) = runs.split_first().map_or((None, &runs[..]), |(first, rest)| (Some(first), rest));
                let operands: String = rest.iter().skip(1).map(|(_, text)| text.as_str()).collect();
                let mut at_byte = 0;
                let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = rest
                    .iter()
                    .skip(1)
                    .map(|(run, text)| {
                        let range = at_byte..at_byte + text.len();
                        at_byte = range.end;
                        (range, HighlightStyle { color: Some(format::run_color(*run, t)), ..HighlightStyle::default() })
                    })
                    .collect();
                h_flex()
                    .h(px(card::ROW_HEIGHT * z))
                    .flex_none()
                    .whitespace_nowrap()
                    .font_family(mono.clone())
                    .text_size(px(11.5 * z))
                    .children(mnemonic.map(|(run, text)| {
                        div().flex_none().min_w(px(MNEMONIC * z)).text_color(format::run_color(*run, t)).child(text.clone())
                    }))
                    .child(div().text_color(t.syntax.punctuation).child(StyledText::new(operands).with_highlights(highlights)))
                    .into_any_element()
            }
            Row::More { count, words } => h_flex()
                .id(("graph-more", index * 1000 + slot))
                .h(px(card::ROW_HEIGHT * z))
                .flex_none()
                .whitespace_nowrap()
                .text_size(px(11. * z))
                .text_color(t.text_faint)
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.open.insert(index);
                        this.relayout();
                        this.select(index, cx);
                    }),
                )
                .child(Row::more_label(*count, words))
                .into_any_element(),
        });
        let (fill, border, width) = if selected { (t.selected_card_bg, t.blue, 1.5) } else { (t.raised_bg, t.veil(0x1f), 1.) };
        v_flex()
            .id(("graph-block", index))
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(rect.w * z))
            .h(px(rect.h * z))
            .overflow_hidden()
            .rounded(px(7. * z))
            .bg(fill)
            .border(px(width))
            .border_color(border)
            .cursor_pointer()
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .h(px(card::HEAD_HEIGHT * z))
                    .gap(px(6. * z))
                    .px(px(10. * z))
                    .border_b_1()
                    .border_color(t.veil(0x14))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(mono.clone())
                            .text_size(px(11.5 * z))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if entry { t.syntax.function } else { t.syntax.branch })
                            .child(title),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.5 * z))
                            .text_color(t.text_faint)
                            .child(card::count_words(block.instructions.len())),
                    ),
            )
            .child(v_flex().w_full().pt(px(4. * z)).px(px(10. * z)).overflow_hidden().children(rows))
            .into_any_element()
    }

    /// The edges under the cards, those into a fold ending at its chip.
    fn render_edges(&self, fold_top: Option<f32>, t: &Tokens) -> impl IntoElement {
        let view = self.view;
        let shown: Vec<bool> = (0..self.layout.cards.len()).map(|index| self.shown(index)).collect();
        let (green, red, grey) = (t.green, t.red, t.text_muted);
        let color = |kind: EdgeKind| match kind {
            EdgeKind::Taken => green,
            EdgeKind::NotTaken => red,
            EdgeKind::Always | EdgeKind::Switch => grey,
        };
        let routes: Vec<(Vec<At>, Hsla, bool)> = self
            .layout
            .routes
            .iter()
            .filter(|route| shown[route.from])
            .filter_map(|route| {
                let points = if shown[route.to] { route.points.clone() } else { cut(&route.points, fold_top?)? };
                Some((points, color(route.kind), route.kind == EdgeKind::Switch))
            })
            .collect();
        let canvas_cell = self.canvas.clone();
        canvas(
            move |bounds, _, _| canvas_cell.set(bounds),
            move |bounds, _, window, _| {
                let z = view.zoom;
                let place = |at: At| {
                    let (x, y) = view.screen(at);
                    point(bounds.origin.x + px(x), bounds.origin.y + px(y))
                };
                for (points, color, dashed) in &routes {
                    let mut path = PathBuilder::stroke(px((1.4 * z).max(1.)));
                    if *dashed {
                        path = path.dash_array(&[px(4. * z), px(3. * z)]);
                    }
                    path.move_to(place(points[0]));
                    // The line stops where the arrowhead starts.
                    let last = points.len() - 1;
                    for (index, at) in points.iter().enumerate().skip(1) {
                        let at = if index == last { At { x: at.x, y: at.y - 6. } } else { *at };
                        path.line_to(place(at));
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, *color);
                    }
                    let tip = points[last];
                    let mut head = PathBuilder::fill();
                    head.move_to(place(tip));
                    head.line_to(place(At { x: tip.x - 4., y: tip.y - 7. }));
                    head.line_to(place(At { x: tip.x + 4., y: tip.y - 7. }));
                    head.close();
                    if let Ok(head) = head.build() {
                        window.paint_path(head, *color);
                    }
                }
            },
        )
        .absolute()
        .inset_0()
    }

    fn render_fold(&self, at: (f32, f32), hidden: &[usize], t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let z = self.view.zoom;
        let mut calls: Vec<String> = Vec::new();
        for &index in hidden {
            for instruction in &self.graph.blocks[index].instructions {
                if instruction.flow.is_call()
                    && let Some(name) = call_name(instruction)
                    && !calls.contains(&name)
                {
                    calls.push(name);
                }
            }
        }
        h_flex()
            .id("graph-more-blocks")
            .absolute()
            .left(px(at.0))
            .top(px(at.1))
            .gap(px(6. * z))
            .pl(px(8. * z))
            .pr(px(9. * z))
            .py(px(4. * z))
            .rounded(px(6. * z))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x14))
            .cursor_pointer()
            .whitespace_nowrap()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.fold = None;
                cx.notify();
            }))
            .child(Icon::new(IconName::ChevronDown).size(px(11.2 * z)).text_color(t.text_muted))
            .child(div().text_size(px(11.5 * z)).text_color(t.text_muted).child(fold_words(hidden.len(), &calls)))
            .into_any_element()
    }

    fn render_legend(&self, t: &Tokens) -> Div {
        let switch = self.layout.routes.iter().any(|route| route.kind == EdgeKind::Switch);
        let item = |color: Hsla, label: &'static str| {
            h_flex()
                .gap(px(5.))
                .child(div().w(px(12.)).h(px(2.)).bg(color))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(label))
        };
        h_flex()
            .absolute()
            .left(px(16.))
            .bottom(px(13.))
            .gap(px(12.))
            .px(px(10.))
            .py(px(5.))
            .rounded(px(7.))
            .bg(t.shade(0x40))
            .child(item(t.green, "jump taken"))
            .child(item(t.red, "not taken"))
            .child(item(t.text_muted, "always"))
            .when(switch, |legend| legend.child(item(t.text_muted, "switch case")))
    }

    fn render_zoom(&self, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let button = |id: &'static str, icon: IconName, size: f32| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .w(px(24.))
                .h(px(22.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|button| button.bg(t.veil(0x0f)))
                .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
        };
        h_flex()
            .id("graph-zoom")
            .absolute()
            .right(px(42.))
            .bottom(px(8.))
            .gap(px(2.))
            .px(px(4.))
            .py(px(3.))
            .rounded(px(7.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1a))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button("graph-zoom-out", IconName::Minus, 13.87).on_click(cx.listener(|this, _, _, cx| this.zoom_step(-1, cx))))
            .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(format!("{:.0}%", self.view.zoom * 100.)))
            .child(button("graph-zoom-in", IconName::Plus, 13.).on_click(cx.listener(|this, _, _, cx| this.zoom_step(1, cx))))
            .child(div().w(px(1.)).h(px(14.)).bg(t.veil(0x1f)))
            .child(
                div()
                    .id("graph-fit")
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|button| button.bg(t.veil(0x0f)))
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child("Fit")
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
            )
    }
}

/// An instruction's runs as a card shows them: a call's name after its
/// operand ("call [rip+0x1d5a6] CreateFileW").
fn shown_runs(instruction: &GraphInstruction, x64: bool, label: &dyn Fn(u64) -> Option<String>) -> Vec<(Run, String)> {
    let shown = Shown {
        text: &instruction.text,
        address: instruction.address,
        size: instruction.size,
        x64,
        target: instruction.target(),
        target_name: instruction.import.as_deref(),
    };
    format::runs(&shown, label)
        .into_iter()
        .map(|(run, text)| match text.strip_prefix("  \u{2192} ") {
            Some(name) if run == Run::Name => (run, format!(" {name}")),
            _ => (run, text),
        })
        .collect()
}

/// What a call reaches, by name.
fn call_name(instruction: &GraphInstruction) -> Option<String> {
    instruction.import.clone().or_else(|| instruction.target().map(|target| format!("sub_{target:x}")))
}

/// "10 more blocks: the calls to IsTextUnicode and sub_140023ae0".
fn fold_words(count: usize, calls: &[String]) -> String {
    let blocks = if count == 1 { "1 more block".to_owned() } else { format!("{count} more blocks") };
    match calls {
        [] => blocks,
        [one] => format!("{blocks}: the call to {one}"),
        [rest @ .., last] if calls.len() <= 3 => format!("{blocks}: the calls to {} and {last}", rest.join(", ")),
        [first, second, ..] => format!("{blocks}: the calls to {first}, {second} and {} more", calls.len() - 2),
    }
}

/// `points` up to `y`, where an edge into the fold meets its chip.
fn cut(points: &[At], y: f32) -> Option<Vec<At>> {
    let mut out = vec![*points.first()?];
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a.y < y && b.y >= y {
            out.push(At { x: a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y), y });
            return (out.len() >= 2 && out[0].y < y).then_some(out);
        }
        out.push(b);
    }
    None
}

impl Focusable for GraphView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GraphView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root = div()
            .id("binary-graph")
            // As the C's: the document's keys match as deep as the focus.
            .key_context("BinaryDocument BinaryGraph")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(t.panel_bg);
        match &self.load {
            Load::Reading => {
                let name = self.function_name(cx);
                return root.child(fetch::progress(
                    "binary-graph-loading",
                    format!("Reading the graph of {name}\u{2026}").into(),
                    None,
                    &t,
                ));
            }
            Load::Failed(message) => {
                let weak = cx.entity().downgrade();
                return root.child(fetch::failure(
                    "binary-graph-failed",
                    "Dove couldn't read this function's graph".into(),
                    message.clone(),
                    move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| this.retry(cx));
                    },
                    &t,
                ));
            }
            Load::Ready => {}
        }
        let size = self.canvas.get().size;
        let resized = self.placed.is_some_and(|placed| placed != size) && !self.moved;
        if (self.placed.is_none() || resized) && f32::from(size.width) > 1. {
            self.place(size);
            if let Some(selected) = self.selected {
                self.reveal(selected);
            }
        }
        if self.placed.is_none() {
            // Placed once the canvas has a size: draw again then.
            let weak = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            });
        }
        let shown: Vec<usize> = (0..self.layout.cards.len()).filter(|index| self.shown(*index)).collect();
        let hidden: Vec<usize> = (0..self.layout.cards.len()).filter(|index| !self.shown(*index)).collect();
        let fold_at = (!hidden.is_empty()).then(|| {
            let left = shown.iter().map(|&index| self.layout.cards[index].x).fold(f32::INFINITY, f32::min);
            let bottom = shown.iter().map(|&index| self.layout.cards[index].bottom()).fold(0., f32::max);
            At { x: left, y: bottom + FOLD_GAP }
        });
        let cards: Vec<AnyElement> = shown.iter().map(|&index| self.render_card(index, &t, cx)).collect();
        let fold = fold_at.map(|at| self.render_fold(self.view.screen(at), &hidden, &t, cx));
        root.on_key_down(cx.listener(Self::key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None))
            .when(self.drag.is_some(), |root| root.cursor(CursorStyle::ClosedHand))
            .child(self.render_edges(fold_at.map(|at| at.y), &t))
            .children(cards)
            .children(fold)
            .child(self.render_legend(&t))
            .child(self.render_zoom(&t, cx))
    }
}

/// The switch fixture's graph (`adjust_sample` in `switch-O0.dll`),
/// as the engine answered for it, for the tests of the graph's parts.
#[cfg(test)]
fn switch_graph() -> FunctionGraph {
    let mut graph = FunctionGraph::new(0x180001000);
    for page in [
        include_str!("../../../../dove-binary/tests/fixtures/graph-switch-0.json"),
        include_str!("../../../../dove-binary/tests/fixtures/graph-switch-1.json"),
        include_str!("../../../../dove-binary/tests/fixtures/graph-switch-2.json"),
    ] {
        graph.append(GraphPage::parse(&serde_json::from_str(page).unwrap()).unwrap()).unwrap();
    }
    graph
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn an_edge_into_the_fold_ends_at_its_chip() {
        let points = [At { x: 10., y: 0. }, At { x: 10., y: 20. }, At { x: 40., y: 20. }, At { x: 40., y: 100. }];
        assert_eq!(
            cut(&points, 60.),
            Some(vec![At { x: 10., y: 0. }, At { x: 10., y: 20. }, At { x: 40., y: 20. }, At { x: 40., y: 60. }])
        );
        assert_eq!(cut(&points, 200.), None, "it never reaches the fold");
    }

    #[test]
    fn the_fold_names_the_calls_it_hides() {
        assert_eq!(fold_words(10, &[]), "10 more blocks");
        assert_eq!(fold_words(1, &["CloseHandle".into()]), "1 more block: the call to CloseHandle");
        assert_eq!(
            fold_words(10, &["IsTextUnicode".into(), "sub_140023ae0".into()]),
            "10 more blocks: the calls to IsTextUnicode and sub_140023ae0"
        );
        let four: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        assert_eq!(fold_words(6, &four), "6 more blocks: the calls to a, b and 2 more");
    }

    #[test]
    fn zooming_keeps_the_anchor_still() {
        let view = View { zoom: 1., pan_x: 40., pan_y: 24. };
        let anchor = (300., 200.);
        let under = view.graph(anchor.0, anchor.1);
        let zoomed = view.zoomed(2., anchor);
        let (x, y) = zoomed.screen(under);
        assert!((x - anchor.0).abs() < 0.001 && (y - anchor.1).abs() < 0.001);
        assert_eq!(view.zoomed(9., anchor).zoom, MAX_ZOOM);
    }
}
