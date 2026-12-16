//! The C of a function document (frame A3; states 06, 10, 13, 15, 16, 17):
//! the function decompiled, every line tied to the instructions it came
//! from. Lines load page by page. The gutter holds each line's address
//! (an offset, for a managed method), its number and a change bar; tokens
//! take the design's colours (`style`); the selected line opens its
//! evidence card under it; a block folds to one line that says what it
//! does (`fold`); an agent's renames wait in a bar ("Worker renamed 2
//! names here · waiting for you · Undo · Keep") with the renamed tokens in
//! pink, read from [`crate::binary::learn`].
//!
//! Keys (state 24, the C view's own while it has focus): N renames in
//! place, ; comments, Y sets a type (`edit`, through `annotate` and
//! `apply_type`), X shows references, Enter follows a call or address,
//! Tab shows the assembly. The right-click menu is state 10's; hovering a
//! name with an address shows what is there (state 15).
//!
//! # Line decorations
//!
//! Other features draw on the lines through one API, each under its own
//! [`Source`] (see `code/decorations.rs` for how sources merge):
//!
//! ```ignore
//! code.update(cx, |code, cx| {
//!     code.set_decorations(Source::Emulator, vec![
//!         Decoration::address(0x140023b6b).bar(t.green).background(with_alpha(t.green, 0x1a))
//!             .badge(Some(IconName::Play), "returned 3", t.green),
//!     ], cx);
//! });
//! code.update(cx, |code, cx| code.clear_decorations(Source::Emulator, cx));
//! ```
//!
//! A decoration is on a line (`Decoration::line(n)`, from 1) or on every
//! line citing an instruction (`Decoration::address(a)`, which follows
//! pages as they load). It sets any of: the row's `background`, the 3px
//! change `bar`, a `marker` dot (a breakpoint: the gutter makes room for a
//! marker column), `emphasis` (the address and number lit, as the paused
//! line), a `badge` at the line's end (a pill in its colour), an `inline`
//! value after the code (`v1 = 0x55d0c8a3e200`) and a view `below` the
//! line. Reads for the features: [`CodeView::lines`] and
//! [`CodeView::selected_line`]; [`CodeView::scroll_to_line`] and
//! [`CodeView::set_show_addresses`]; [`CodeEvent`]s say when a page loads
//! and when a line is selected.

pub mod decorations;
mod edit;
pub(crate) mod fetch;
mod fold;
pub mod style;

use std::{cell::Cell, collections::HashMap, ops::RangeInclusive, rc::Rc, time::Duration};

use dove_binary::wire::{
    BinaryRef, Status,
    bytes::ReadNativeBytes,
    calls::{CallDirection, CallPage},
    data_at::{self, DataAt, Pointee},
    decompile::{Decompilation, Decompile, PseudoLine, Step, TokenKind},
    flow::{FlowQuestion, What},
    hex,
    instructions::{Instruction, InstructionPage, InstructionsAt},
    managed::{Artifact, ManagedPage},
    references::{XrefPage, XrefTarget},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

pub use decorations::{Badge, Decoration, Source};
pub use dove_binary::wire::managed::Method;
use edit::{Edit, Named};
use style::{Class, Span};

use super::{ShowAssembly, ShowBytes, ShowGraph, ShowReferences};
use crate::{
    binary::{
        AskAboutFunction, Comment, CopyAddress, FindReferences, FollowCall, Rename, SetType, StepInto, StepOver,
        learn::{KeepHere, Learn, ToggleBookmark, Token as LearnToken},
        session::{BinaryKey, BinarySession, Place, SessionEvent, StringUse, Target},
    },
    kit::{Menu, MenuEvent, MenuItem, menu_overlay},
    theme::{Tokens, tokens, with_alpha},
};

/// A code row and its text's line height (frame A3).
const ROW: f32 = 20.;
const TEXT_LINE: f32 = 17.;
const CODE_SIZE: f32 = 12.5;
/// Gutter columns: address, marker (only with markers), number, change
/// bar, gap.
const ADDRESS_WIDTH: f32 = 86.;
const MARKED_ADDRESS_WIDTH: f32 = 72.;
const MARKER_WIDTH: f32 = 16.;
const NUMBER_WIDTH: f32 = 34.;
const MARKED_NUMBER_WIDTH: f32 = 30.;
const BAR_WIDTH: f32 = 3.;
const BAR_GAP: f32 = 10.;
/// How long the pointer rests on a name before its card shows, and how
/// long the card stays once the pointer leaves it.
const HOVER_DELAY: Duration = Duration::from_millis(450);
const HOVER_LINGER: Duration = Duration::from_millis(250);
/// Instruction texts kept for evidence cards.
const CACHED_INSTRUCTIONS: usize = 4096;

/// What the view shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Shows {
    /// The native function starting here.
    Function(u64),
    Method(Method),
}

/// Where loading stands.
#[derive(Clone, Debug, PartialEq)]
enum Progress {
    Loading(Option<String>),
    Idle,
    Failed(SharedString),
}

/// What happened in the view, for the features that decorate it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeEvent {
    /// A page of lines landed (or the function was decompiled again).
    Loaded,
    /// A line was selected: its number (from 1) and its instruction.
    LineSelected { line: usize, address: Option<u64> },
}

/// What a function document's header says of the C (`CodeView::summary`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeSummary {
    /// The name shown: the saved one, else the engine's.
    pub name: Option<SharedString>,
    /// The engine's own name when a saved one replaces it (`sub_14000ca10`).
    pub original: Option<SharedString>,
    pub state: CodeState,
    /// The calling convention the C assumes (`microsoft_x64`), from its
    /// `// assumes:` line.
    pub convention: Option<SharedString>,
    /// Instructions the C does not model ("2 instructions not modeled").
    pub unmodeled: usize,
}

/// How far the C of a function is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeState {
    Decompiling,
    Complete,
    Partial,
    Failed,
}

/// A row of the code list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// The agent's bar, above the first line it changed.
    Hunk,
    Line(usize),
    /// The rename, comment or type editor's card under a line.
    Editor(usize),
    /// The hover card under a line.
    Hover(usize),
    /// The evidence card under the selected line.
    Evidence(usize),
    /// A decoration's view under a line.
    Below(usize, usize),
    /// A fold, by index in the folds.
    Fold(usize),
}

/// A name the pointer rests on, its card's data as it comes.
struct Hover {
    line: usize,
    range: std::ops::Range<usize>,
    address: u64,
    data: Option<Result<DataAt, SharedString>>,
    users: Option<(Vec<String>, usize)>,
    shown: bool,
    /// The pointer is on the card.
    on_card: bool,
}

/// An open rename, comment or type field.
struct Editor {
    edit: Edit,
    line: usize,
    /// The token the field takes the place of (a rename).
    range: Option<std::ops::Range<usize>>,
    input: Entity<InputState>,
    /// The name before ("was sub_14000b1c8").
    was: Option<SharedString>,
    /// Callers or places the rename also changes.
    also: Option<usize>,
    error: Option<SharedString>,
    saving: bool,
    _subscriptions: Vec<Subscription>,
}

pub struct CodeView {
    session: Entity<BinarySession>,
    learn: Entity<Learn>,
    key: BinaryKey,
    shows: Shows,
    focus_handle: FocusHandle,
    list: ListState,
    rows: Vec<Row>,
    decompilation: Option<Decompilation>,
    /// The next native page's request, while pages remain.
    next: Option<Decompile>,
    /// The managed pseudocode's pin and its next page.
    artifact: Option<(Artifact, Option<usize>)>,
    progress: Progress,
    /// Lines whose instructions the C does not model, with those
    /// instructions (`address`, `text`) where known.
    unmodeled: HashMap<usize, Vec<(u64, String)>>,
    /// The longest line, in characters, for scrolling sideways.
    longest: usize,
    selected: Option<usize>,
    /// The selected line's card of instructions is open: you clicked the
    /// line. A place you went to (a jump, a hit, an agent's show) is
    /// selected without it, and a question about a value closes it: the
    /// Flow panel answers.
    evidence: bool,
    /// The token the keys act on: its line and byte range.
    caret: Option<(usize, std::ops::Range<usize>)>,
    /// The token under the pointer: its line and span.
    pointer: Option<(usize, Span)>,
    instructions: HashMap<u64, Instruction>,
    folds: Vec<RangeInclusive<usize>>,
    decorations: decorations::Decorations,
    /// The decorations merged per line, as of the last render.
    looks: HashMap<usize, decorations::Look>,
    show_addresses: bool,
    /// The bar over an agent's waiting changes ("AI renamed 2 names here");
    /// the C beside the graph (A5) leaves it to the function's own C.
    hunk_bar: bool,
    hover: Option<Hover>,
    editor: Option<Editor>,
    menu: Option<(Entity<Menu>, Subscription)>,
    scroll_x: Pixels,
    char_width: Pixels,
    viewport: Rc<Cell<Bounds<Pixels>>>,
    /// The width the list's rows were measured at: cards wrap with it.
    measured_width: Pixels,
    load: Option<Task<()>>,
    card_load: Option<Task<()>>,
    /// The bytes of the string whose use is selected (B1's card), by its
    /// address.
    string_bytes: Option<(u64, Vec<u8>)>,
    string_load: Option<Task<()>>,
    hover_task: Option<Task<()>>,
    edit_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// The bytes a string's card shows: one line.
const STRING_CARD_BYTES: usize = 32;

impl EventEmitter<CodeEvent> for CodeView {}

impl Focusable for CodeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CodeView {
    /// The C of the native function at `address` in `key`, for its
    /// document (whose chrome draws the header).
    pub fn for_function(session: Entity<BinarySession>, key: BinaryKey, address: u64, cx: &mut Context<Self>) -> Self {
        Self::new(session, key, Shows::Function(address), cx)
    }

    /// A managed method as C (states 16, 17; D1's Pseudocode): offsets in
    /// place of addresses.
    pub fn for_method(session: Entity<BinarySession>, key: BinaryKey, method: Method, cx: &mut Context<Self>) -> Self {
        Self::new(session, key, Shows::Method(method), cx)
    }

    fn new(session: Entity<BinarySession>, key: BinaryKey, shows: Shows, cx: &mut Context<Self>) -> Self {
        let learn = Learn::of(&session, cx);
        let subscriptions = vec![
            cx.observe(&learn, |_, _, cx| cx.notify()),
            cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| match *event {
                SessionEvent::Ready(at) if at == key => this.start(cx),
                SessionEvent::Selected(at) | SessionEvent::Navigated(at) if at == key => this.follow_selection(cx),
                SessionEvent::Closed(at) if at == key => {
                    this.load = None;
                    cx.notify();
                }
                _ => {}
            }),
        ];
        let mut this = Self {
            session,
            learn,
            key,
            shows,
            focus_handle: cx.focus_handle(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            rows: Vec::new(),
            decompilation: None,
            next: None,
            artifact: None,
            progress: Progress::Idle,
            unmodeled: HashMap::new(),
            longest: 0,
            selected: None,
            evidence: false,
            caret: None,
            pointer: None,
            instructions: HashMap::new(),
            folds: Vec::new(),
            decorations: decorations::Decorations::default(),
            looks: HashMap::new(),
            show_addresses: true,
            hunk_bar: true,
            hover: None,
            editor: None,
            menu: None,
            scroll_x: px(0.),
            char_width: px(7.5),
            viewport: Rc::new(Cell::new(Bounds::default())),
            measured_width: px(0.),
            load: None,
            card_load: None,
            string_bytes: None,
            string_load: None,
            hover_task: None,
            edit_task: None,
            _subscriptions: subscriptions,
        };
        this.start(cx);
        this
    }

    // ---- What the features read and set ----

    /// The function's start (the method's first offset: 0).
    fn function(&self) -> u64 {
        match &self.shows {
            Shows::Function(address) => *address,
            Shows::Method(_) => 0,
        }
    }

    fn is_native(&self) -> bool {
        matches!(self.shows, Shows::Function(_))
    }

    /// The lines loaded so far (all pages; empty while decompiling).
    pub fn lines(&self) -> &[PseudoLine] {
        self.decompilation.as_ref().map_or(&[], |decompilation| &decompilation.lines)
    }

    /// The selected line, counted from 1 as the gutter numbers it.
    pub fn selected_line(&self) -> Option<usize> {
        self.selected.map(|line| line + 1)
    }

    /// The selected line's own instruction (the one its gutter shows): a
    /// breakpoint there stops on that line, not on an earlier one read from
    /// the same instruction.
    pub fn selected_address(&self) -> Option<u64> {
        self.line_address(self.selected?)
    }

    /// The C as shown, for an agent asked about it.
    pub fn text(&self) -> Option<String> {
        Some(self.decompilation.as_ref()?.copy_text())
    }

    /// Set `source`'s decorations, replacing what it set before.
    pub fn set_decorations(&mut self, source: Source, decorations: Vec<Decoration>, cx: &mut Context<Self>) {
        if self.decorations.set(source, decorations) {
            cx.notify();
        }
    }

    /// Take `source`'s decorations away.
    pub fn clear_decorations(&mut self, source: Source, cx: &mut Context<Self>) {
        self.set_decorations(source, Vec::new(), cx);
    }

    /// Bring line `line` (from 1) into view, unfolding it.
    pub fn scroll_to_line(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some(index) = line.checked_sub(1) else { return };
        self.reveal(index, cx);
    }

    /// Show each line's address in the gutter (A3), or only its number
    /// (the C beside the graph, A5).
    pub fn set_show_addresses(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_addresses != show {
            self.show_addresses = show;
            cx.notify();
        }
    }

    /// Whether the bar over an agent's waiting changes shows.
    pub fn set_hunk_bar(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.hunk_bar != on {
            self.hunk_bar = on;
            self.sync_rows(cx);
            cx.notify();
        }
    }

    /// What the document's header says of this C.
    pub fn summary(&self) -> Option<CodeSummary> {
        let decompilation = self.decompilation.as_ref();
        let state = match (decompilation, &self.progress) {
            (None, Progress::Failed(_)) => CodeState::Failed,
            (None, _) | (Some(_), Progress::Loading(_)) => CodeState::Decompiling,
            (Some(decompilation), _) if is_partial(decompilation) || !self.unmodeled.is_empty() => CodeState::Partial,
            (Some(_), _) => CodeState::Complete,
        };
        let saved = decompilation.and_then(|decompilation| decompilation.annotated_name.clone());
        let engine = decompilation.and_then(|decompilation| decompilation.name.clone());
        let original = saved.as_ref().and(engine.clone()).filter(|engine| Some(engine) != saved.as_ref()).map(SharedString::from);
        let convention = decompilation.and_then(|decompilation| {
            let first = decompilation.lines.first()?.shown();
            let rest = first.split_once("assumes:")?.1.trim_start();
            let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            (!name.is_empty()).then(|| SharedString::from(name))
        });
        let unmodeled = match (&self.artifact, decompilation) {
            (Some((artifact, _)), _) => artifact.unmodeled.max(self.unmodeled.len()),
            (None, Some(decompilation)) => decompilation.unmodeled.len(),
            (None, None) => 0,
        };
        let name = match &self.shows {
            Shows::Method(method) => self.method_name(method),
            Shows::Function(_) => saved.or(engine).map(SharedString::from),
        };
        Some(CodeSummary { name, original, state, convention, unmodeled })
    }

    /// A method's name: the one it was opened with, else the one its
    /// pseudocode's metadata gives.
    fn method_name(&self, method: &Method) -> Option<SharedString> {
        Some(method.name.as_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| self.artifact.as_ref().and_then(|(artifact, _)| artifact.name.clone()))
            .map(SharedString::from)
    }

    // ---- Loading ----

    /// Load the pages not loaded yet.
    fn start(&mut self, cx: &mut Context<Self>) {
        if self.load.is_some() || matches!(self.progress, Progress::Failed(_)) {
            return;
        }
        let Some((client, reference)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.reference()?)))
        else {
            return;
        };
        match self.shows.clone() {
            Shows::Function(address) => {
                if self.decompilation.is_none() {
                    self.next = Some(Decompile::new(reference, address));
                }
                if self.next.is_none() {
                    return;
                }
                self.progress = Progress::Loading(None);
                let executor = cx.background_executor().clone();
                self.load = Some(cx.spawn(async move |this, cx| {
                    loop {
                        let Ok(Some(mut request)) = this.read_with(cx, |this, _| this.next.clone()) else {
                            break;
                        };
                        loop {
                            let reply = client.call("decompile", request.arguments()).await;
                            let step = request.read(reply);
                            let wait = match &step {
                                Step::Again { after_ms, .. } => Some(*after_ms),
                                _ => None,
                            };
                            let done = this.update(cx, |this, cx| this.took(&request, step, cx));
                            match (done, wait) {
                                (Ok(false), Some(after_ms)) => executor.timer(Duration::from_millis(after_ms)).await,
                                (Ok(false), None) => break,
                                _ => {
                                    let _ = this.update(cx, |this, _| this.load = None);
                                    return;
                                }
                            }
                        }
                    }
                    let _ = this.update(cx, |this, _| this.load = None);
                }));
            }
            Shows::Method(method) => {
                self.progress = Progress::Loading(None);
                let executor = cx.background_executor().clone();
                self.load = Some(cx.spawn(async move |this, cx| {
                    let runtime = method.selector.runtime();
                    let pinned = this.read_with(cx, |this, _| this.artifact.clone()).ok().flatten();
                    let (artifact, mut offset) = match pinned {
                        Some((artifact, next)) => (artifact, next),
                        None => {
                            let built = fetch::call(&client, runtime.build_tool(), method.build_arguments(), &executor, |_| {}).await;
                            match built.and_then(|reply| Artifact::from_build(&reply).map_err(SharedString::from)) {
                                Ok(artifact) => (artifact, Some(0)),
                                Err(message) => {
                                    let _ = this.update(cx, |this, cx| this.failed(message, cx));
                                    return;
                                }
                            }
                        }
                    };
                    let pin = artifact.artifact_id.clone().unwrap_or_default();
                    while let Some(at) = offset {
                        let reply = fetch::call(&client, runtime.read_tool(), method.read_arguments(&pin, at), &executor, |_| {}).await;
                        let page = match reply {
                            Ok(reply) => ManagedPage::parse(runtime, &reply),
                            Err(message) => {
                                let _ = this.update(cx, |this, cx| this.failed(message, cx));
                                return;
                            }
                        };
                        offset = page.next_offset.filter(|next| *next > at);
                        let artifact = artifact.clone();
                        if this.update(cx, |this, cx| this.took_managed(artifact, page, cx)).is_err() {
                            return;
                        }
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.load = None;
                        this.progress = Progress::Idle;
                        cx.notify();
                    });
                }));
            }
        }
        cx.notify();
    }

    fn failed(&mut self, message: SharedString, cx: &mut Context<Self>) {
        self.progress = Progress::Failed(message);
        self.load = None;
        cx.notify();
    }

    /// Take one step of loading. True when loading ends.
    fn took(&mut self, request: &Decompile, step: Step, cx: &mut Context<Self>) -> bool {
        let ended = match step {
            Step::Page(page) => {
                self.next = request.next_page(&page);
                let appended = match self.decompilation.as_mut() {
                    Some(whole) => whole.append(*page),
                    None => {
                        self.decompilation = Some(*page);
                        Ok(())
                    }
                };
                match appended {
                    Ok(()) => {
                        self.loaded(cx);
                        self.progress = if self.next.is_some() { Progress::Loading(None) } else { Progress::Idle };
                        self.next.is_none()
                    }
                    Err(message) => {
                        self.next = None;
                        self.progress = Progress::Failed(message.into());
                        true
                    }
                }
            }
            Step::Again { preparing, .. } => {
                self.progress = Progress::Loading(fetch::preparing_label(preparing.as_ref()));
                false
            }
            Step::Failed(message) => {
                self.progress = Progress::Failed(message.into());
                true
            }
        };
        cx.notify();
        ended
    }

    fn took_managed(&mut self, artifact: Artifact, page: ManagedPage, cx: &mut Context<Self>) {
        let first = self.lines().len();
        for index in &page.unmodeled {
            self.unmodeled.insert(first + index, Vec::new());
        }
        let whole = self.decompilation.get_or_insert_with(|| Decompilation {
            status: artifact.status.clone(),
            total_lines: artifact.line_count,
            artifact_id: artifact.artifact_id.clone(),
            warnings: artifact.diagnostics.clone(),
            ..Decompilation::default()
        });
        whole.lines.extend(page.lines);
        whole.next_offset = page.next_offset;
        self.artifact = Some((artifact, page.next_offset));
        self.loaded(cx);
        cx.notify();
    }

    /// After a page: the longest line, the lines not modelled, the
    /// selection, and the features told.
    fn loaded(&mut self, cx: &mut Context<Self>) {
        let Some(decompilation) = &self.decompilation else { return };
        self.longest = decompilation.lines.iter().map(|line| line.shown().chars().count()).max().unwrap_or(0);
        if self.is_native() {
            self.unmodeled = unmodeled_lines(decompilation);
        }
        self.follow_selection(cx);
        cx.emit(CodeEvent::Loaded);
    }

    /// Decompile again from the first line (after a rename, a comment or a
    /// type changed it).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load = None;
        self.decompilation = None;
        self.next = None;
        self.artifact = None;
        self.progress = Progress::Idle;
        self.start(cx);
    }

    /// Retry after a failure, keeping the lines that loaded.
    fn retry(&mut self, cx: &mut Context<Self>) {
        self.progress = Progress::Idle;
        if self.is_native() && self.decompilation.is_some() && self.next.is_none() {
            self.decompilation = None;
        }
        self.start(cx);
    }

    // ---- Selection ----

    /// The session's selected address in this function, when any.
    fn session_address(&self, cx: &App) -> Option<u64> {
        let binary = self.session.read(cx).get(self.key)?;
        let place = binary.place.as_ref()?;
        (self.is_native() && place.function == Some(self.function())).then_some(place.address).flatten()
    }

    /// Select the line citing the session's selected address (else the
    /// line of the closest instruction before it), unless the selected
    /// line cites it already.
    fn follow_selection(&mut self, cx: &mut Context<Self>) {
        self.fetch_string_bytes(cx);
        let Some(address) = self.session_address(cx) else { return };
        let Some(decompilation) = &self.decompilation else { return };
        if self.selected.and_then(|line| decompilation.lines.get(line)).is_some_and(|line| line.cites(address)) {
            return;
        }
        let Some(line) = decompilation.line_citing(address).or_else(|| decompilation.line_near(address)) else { return };
        self.evidence = false;
        self.select_line(line, cx);
        self.reveal_place(line, cx);
        cx.notify();
    }

    /// A place came here (a jump, an agent's show, a string's use): its
    /// line a third of the way down with the lines before it, so the card
    /// under it shows even once the bottom panel opens; from the first
    /// line when it is in the first half screen.
    fn reveal_place(&mut self, line: usize, cx: &mut Context<Self>) {
        self.folds.retain(|fold| !fold.contains(&line));
        self.sync_rows(cx);
        let Some(row) = self.rows.iter().position(|row| *row == Row::Line(line)) else { return };
        let visible = (f32::from(self.viewport.get().size.height) / ROW).max(8.) as usize;
        let top = if row < visible / 2 { 0 } else { row - visible / 3 };
        self.list.scroll_to(ListOffset { item_ix: top, offset_in_item: px(0.) });
        cx.notify();
    }

    /// The token the caret is on ("rcx"), for the composer's chip.
    pub fn caret_token(&self) -> Option<SharedString> {
        let (line, range) = self.caret.as_ref()?;
        let text = self.lines().get(*line)?.shown().get(range.clone())?.trim();
        (!text.is_empty()).then(|| SharedString::from(text.to_owned()))
    }

    /// The string whose use is the session's selected address here.
    fn string_use(&self, cx: &App) -> Option<StringUse> {
        let site = self.session_address(cx)?;
        self.session.read(cx).get(self.key)?.string_use.clone().filter(|string| string.site == site)
    }

    /// Read the bytes of the string whose use is selected, for its card.
    fn fetch_string_bytes(&mut self, cx: &mut Context<Self>) {
        let Some(string) = self.string_use(cx) else { return };
        if self.string_bytes.as_ref().is_some_and(|(at, _)| *at == string.address) {
            return;
        }
        let Some((client, binary_id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let request = ReadNativeBytes { binary_id, address: string.address, length: (string.size as usize).clamp(1, STRING_CARD_BYTES) };
        let executor = cx.background_executor().clone();
        self.string_load = Some(cx.spawn(async move |this, cx| {
            let read = fetch::call(&client, "read_native_bytes", request.arguments(), &executor, |_| {})
                .await
                .and_then(|reply| request.parse(&reply).map_err(SharedString::from));
            let Ok(read) = read else { return };
            let _ = this.update(cx, |this, cx| {
                this.string_bytes = Some((read.address, read.bytes));
                // The card's rows changed: its height is measured again.
                this.list.remeasure();
                cx.notify();
            });
        }));
    }

    /// Unfold `line` and scroll it into view.
    fn reveal(&mut self, line: usize, cx: &mut Context<Self>) {
        self.folds.retain(|fold| !fold.contains(&line));
        self.sync_rows(cx);
        if let Some(row) = self.rows.iter().position(|row| *row == Row::Line(line)) {
            self.list.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    /// The address of line `line`'s own instruction (a breakpoint on it
    /// stops there).
    fn line_address(&self, line: usize) -> Option<u64> {
        self.decompilation.as_ref()?.own_address(line)
    }

    /// Select `line` and fetch the disassembly its card shows.
    fn select_line(&mut self, line: usize, cx: &mut Context<Self>) {
        if self.selected == Some(line) {
            return;
        }
        self.selected = Some(line);
        if self.caret.as_ref().is_some_and(|(at, _)| *at != line) {
            self.caret = None;
        }
        cx.emit(CodeEvent::LineSelected { line: line + 1, address: self.line_address(line) });
        if !self.is_native() {
            return;
        }
        let Some(pseudo) = self.lines().get(line) else { return };
        let missing: Vec<u64> =
            pseudo.cited().iter().map(|span| span.address).filter(|address| !self.instructions.contains_key(address)).collect();
        if !missing.is_empty() {
            self.fetch_instructions(missing, cx);
        }
    }

    fn fetch_instructions(&mut self, addresses: Vec<u64>, cx: &mut Context<Self>) {
        let Some((client, binary_id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let executor = cx.background_executor().clone();
        self.card_load = Some(cx.spawn(async move |this, cx| {
            for address in addresses {
                let arguments = InstructionsAt { binary_id: binary_id.clone(), address, count: 1 }.arguments();
                let Ok(reply) = fetch::call(&client, "instructions_at", arguments, &executor, |_| {}).await else { continue };
                let Some(row) = InstructionPage::parse(&reply).instructions.into_iter().find(|row| row.address == address) else {
                    continue;
                };
                let stored = this.update(cx, |this, cx| {
                    if this.instructions.len() >= CACHED_INSTRUCTIONS {
                        this.instructions.clear();
                    }
                    this.instructions.insert(address, row);
                    // The card's rows changed: its height is measured again.
                    this.list.remeasure();
                    cx.notify();
                });
                if stored.is_err() {
                    return;
                }
            }
        }));
    }

    /// A click on line `line`: select it and its instruction, and the
    /// token under the pointer; a double click on a name goes there.
    fn click_line(&mut self, line: usize, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        let token = self.pointer.clone().filter(|(at, _)| *at == line).map(|(_, span)| span);
        self.caret = token.as_ref().map(|span| (line, span.range.clone()));
        if event.click_count() >= 2
            && let Some(span) = &token
            && span.target.is_some()
        {
            self.follow(cx);
            return;
        }
        self.evidence = true;
        self.select_line(line, cx);
        if let Some(address) = self.line_address(line)
            && self.is_native()
        {
            self.session.update(cx, |session, cx| session.select(self.key, address, cx));
        }
        cx.notify();
    }

    // ---- Tokens ----

    /// The span at the caret, else the first one naming an address on the
    /// selected line.
    fn caret_span(&self) -> Option<(usize, Span)> {
        if let Some((line, range)) = &self.caret {
            let pseudo = self.lines().get(*line)?;
            return style::spans(pseudo).into_iter().find(|span| span.range == *range).map(|span| (*line, span));
        }
        let line = self.selected?;
        let pseudo = self.lines().get(line)?;
        style::spans(pseudo).into_iter().find(|span| span.target.is_some()).map(|span| (line, span))
    }

    /// What a span names, for N, Y and the menu.
    fn named(&self, line: usize, span: &Span) -> Option<Named> {
        let pseudo = self.lines().get(line)?;
        let token = pseudo.tokens.get(span.token?)?;
        let identifier = &pseudo.text[token.range.clone()];
        Named::of(token.kind, token.address(), identifier, self.function())
    }

    /// The learn API's name for a span, for its pink mark.
    fn learn_token(&self, line: &PseudoLine, span: &Span) -> Option<LearnToken> {
        let token = line.tokens.get(span.token?)?;
        match token.kind {
            TokenKind::Function | TokenKind::Import => Some(LearnToken::Function(token.address()?)),
            TokenKind::Global => Some(LearnToken::Global(token.address()?)),
            TokenKind::Local | TokenKind::Param => {
                Some(LearnToken::Variable { function: self.function(), identifier: line.text[token.range.clone()].to_owned() })
            }
            _ => None,
        }
    }

    // ---- Actions ----

    /// Enter: go where the token at the caret points: a function opens at
    /// its start; data is shown in the function holding it.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some((line, span)) = self.caret_span() else { return };
        let Some(address) = span.target else { return };
        let function =
            self.lines().get(line).and_then(|pseudo| pseudo.tokens.get(span.token?)).is_some_and(|token| token.kind == TokenKind::Function);
        let name = self.lines().get(line).map(|pseudo| SharedString::from(pseudo.shown()[span.range.clone()].to_owned()));
        let key = self.key;
        self.session.update(cx, |session, cx| {
            if function {
                session.navigate(key, Place { function: Some(address), address: Some(address), name }, cx);
            } else {
                session.show(key, Target { function: None, address: Some(address) }, cx).detach();
            }
        });
    }

    /// The address the menu and X act on: the token's, else the line's
    /// instruction.
    fn subject_address(&self) -> Option<u64> {
        self.caret_span().and_then(|(_, span)| span.target).or_else(|| self.selected.and_then(|line| self.line_address(line)))
    }

    /// Select `address` and show another part of the view.
    fn show_in(&mut self, address: Option<u64>, action: Box<dyn Action>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(address) = address.filter(|_| self.is_native()) {
            self.session.update(cx, |session, cx| session.select(self.key, address, cx));
        }
        window.dispatch_action(action, cx);
    }

    /// X: References to the name at the caret, or to the line's
    /// instruction.
    fn references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_native() {
            return;
        }
        let name = self.caret_span().and_then(|(line, span)| {
            span.target?;
            Some(SharedString::from(self.lines().get(line)?.shown()[span.range].to_owned()))
        });
        let Some(address) = self.subject_address() else { return };
        super::references::show_for(&self.session, self.key, address, name, window, cx);
    }

    /// The flow questions for the token at the caret on `line` (state
    /// 10): where it comes from, where it goes, what callers pass.
    fn flow_questions(&self, line: usize, span: Option<&Span>) -> [Option<super::flow::Ask>; 3] {
        let Some(pseudo) = self.lines().get(line) else { return [None, None, None] };
        let at = pseudo.source.as_ref().map(|source| source.address);
        let token = span.and_then(|span| Some((span, pseudo.tokens.get(span.token?)?)));
        let text = span.map(|span| pseudo.shown()[span.range.clone()].to_owned());
        let parameter = token
            .filter(|(_, token)| token.kind == TokenKind::Param)
            .and_then(|(_, token)| self.parameter_index(&pseudo.text[token.range.clone()]));
        let shown = pseudo.shown();
        // The token is an argument of the line's call: ask at the call.
        let argument = span.and_then(|span| call_argument(shown, span.range.start));
        let call = self.call_address(pseudo);
        let context: SharedString = match &argument {
            Some((n, callee)) => format!("line {} · argument {n} of {callee}", line + 1).into(),
            None => format!("line {}", line + 1).into(),
        };
        let ask = |question: FlowQuestion| super::flow::Ask {
            question,
            subject: text.clone().map(SharedString::from),
            context: Some(context.clone()),
        };
        let origin = at.map(|at| {
            let (at, what) = match (&argument, token) {
                (Some((n, _)), _) => (call.unwrap_or(at), What::Arg(*n)),
                (None, Some((_, token))) if style::is_register(&pseudo.text[token.range.clone()]) => {
                    (at, What::Register(pseudo.text[token.range.clone()].to_owned()))
                }
                _ if shown.trim_start().starts_with("return") => (at, What::Return),
                _ if call.is_some() => (call.unwrap_or(at), What::Target),
                _ => (at, What::Store),
            };
            ask(FlowQuestion::Origin { at, what })
        });
        let uses = match (parameter, call) {
            (Some(n), _) => Some(ask(FlowQuestion::Uses { at: self.function(), what: format!("param:{n}") })),
            (None, Some(call)) => Some(ask(FlowQuestion::Uses { at: call, what: "result".to_owned() })),
            (None, None) => None,
        };
        let callers = Some(ask(FlowQuestion::Callers { function: self.function(), arg: parameter.unwrap_or(1) }));
        [origin, uses, callers]
    }

    /// The call instruction a line cites: a call site, else a cited
    /// instruction the disassembly says is a call.
    fn call_address(&self, pseudo: &PseudoLine) -> Option<u64> {
        pseudo.call_sites.first().map(|site| site.address).or_else(|| {
            pseudo.cited().into_iter().map(|span| span.address).find(|address| {
                self.instructions.get(address).is_some_and(|instruction| {
                    instruction.target.as_ref().is_some_and(|target| target.is_call()) || instruction.split().0 == "call"
                })
            })
        })
    }

    /// Which parameter of the function `identifier` is (from 1), by its
    /// place in the signature line.
    fn parameter_index(&self, identifier: &str) -> Option<u32> {
        let function = self.function();
        let signature = self.lines().iter().take(8).find(|line| line.tokens.iter().any(|token| token.address() == Some(function)))?;
        let index = signature
            .tokens
            .iter()
            .filter(|token| token.kind == TokenKind::Param)
            .position(|token| &signature.text[token.range.clone()] == identifier)?;
        u32::try_from(index + 1).ok()
    }

    fn ask_flow(&mut self, which: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = self.selected else { return };
        let span = self.caret.as_ref().and_then(|(at, range)| {
            (*at == line).then(|| style::spans(self.lines().get(line)?).into_iter().find(|span| span.range == *range)).flatten()
        });
        let Some(ask) = self.flow_questions(line, span.as_ref()).into_iter().nth(which).flatten() else { return };
        self.evidence = false;
        cx.notify();
        super::flow::ask(&self.session, self.key, ask, window, cx);
    }

    fn copy_address(&mut self, cx: &mut Context<Self>) {
        if let Some(address) = self.subject_address() {
            cx.write_to_clipboard(ClipboardItem::new_string(hex(address)));
        }
    }

    fn bookmark(&mut self, cx: &mut Context<Self>) {
        let Some(address) = self.subject_address().or_else(|| self.is_native().then(|| self.function())) else { return };
        let key = self.key;
        self.learn.update(cx, |learn, cx| learn.toggle_bookmark(key, address, cx)).detach();
    }

    // ---- Editing (N, ;, Y) ----

    /// N: rename the name at the caret (the function when none).
    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_native() {
            return;
        }
        let (line, span, named) = match self.caret_span().and_then(|(line, span)| Some((line, span.clone(), self.named(line, &span)?))) {
            Some(found) => found,
            None => {
                // The function's own name on its signature line.
                let function = self.function();
                let Some((line, span)) = self.lines().iter().enumerate().take(8).find_map(|(index, pseudo)| {
                    style::spans(pseudo).into_iter().find(|span| span.target == Some(function)).map(|span| (index, span))
                }) else {
                    return;
                };
                (line, span, Named::Function(function))
            }
        };
        let current = self.lines()[line].shown()[span.range.clone()].to_owned();
        // The name it had first (a name given before), else the one it has.
        let was = span
            .renamed_from
            .clone()
            .or_else(|| match &named {
                Named::Function(address) => self.learn.read(cx).original_name(self.key, *address).map(|name| name.to_string()),
                _ => None,
            })
            .or_else(|| Some(current.clone()));
        self.open_editor(Edit::Rename(named.clone()), line, Some(span.range.clone()), &current, was.map(SharedString::from), window, cx);
        // How many places the rename also changes.
        let Some((client, binary_id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let reference = BinaryRef::Id(binary_id);
        let executor = cx.background_executor().clone();
        self.edit_task = Some(cx.spawn(async move |this, cx| {
            let also = match named {
                Named::Function(address) => {
                    let arguments = CallDirection::Callers.arguments(&reference, address, 0);
                    let reply = fetch::call(&client, CallDirection::Callers.tool(), arguments, &executor, |_| {}).await;
                    reply
                        .ok()
                        .and_then(|reply| CallPage::parse(&reply, CallDirection::Callers).ok())
                        .map(|page| page.total.unwrap_or(page.rows.len()))
                }
                Named::Global(address) => {
                    let reply =
                        fetch::call(&client, "xrefs", XrefTarget::Address(address).arguments(&reference, 0, 1), &executor, |_| {}).await;
                    reply.ok().and_then(|reply| XrefPage::parse(&reply).ok()).and_then(|page| page.total)
                }
                Named::Variable { .. } => None,
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(editor) = this.editor.as_mut() {
                    editor.also = also;
                    cx.notify();
                }
            });
        }));
    }

    /// ;: comment the selected line (the function, for a line citing no
    /// instruction).
    fn comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_native() {
            return;
        }
        let Some(line) = self.selected.or(Some(0)).filter(|line| *line < self.lines().len()) else { return };
        let edit = match self.line_address(line) {
            Some(address) => Edit::Comment(address),
            None => Edit::FunctionComment(self.function()),
        };
        self.open_editor(edit, line, None, "", None, window, cx);
    }

    /// A bookmark was just made at `address` (Ctrl D): its note, in a field
    /// under the line it is on (state 23's "writes ff fe before saving").
    /// Enter keeps the note, Esc the bookmark alone.
    pub fn note_bookmark(&mut self, address: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_native() || self.editor.is_some() {
            return;
        }
        let Some(decompilation) = &self.decompilation else { return };
        let line = decompilation.line_citing(address).or_else(|| decompilation.line_near(address)).or(self.selected).unwrap_or(0);
        if line >= self.lines().len() {
            return;
        }
        self.open_editor(Edit::Bookmark(address), line, None, "", None, window, cx);
    }

    /// Y: set the type of the name at the caret (the function's prototype
    /// when none).
    fn set_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_native() {
            return;
        }
        let found = self.caret_span().and_then(|(line, span)| Some((line, self.named(line, &span)?)));
        let (line, named) = found.unwrap_or((self.selected.unwrap_or(0), Named::Function(self.function())));
        let texts: Vec<&str> = self.lines().iter().map(PseudoLine::shown).collect();
        let start = match &named {
            Named::Variable { identifier, .. } => edit::declared_type(&texts, identifier).unwrap_or_default(),
            // The signature line as the C writes it, without its brace.
            Named::Function(address) if *address == self.function() => texts
                .iter()
                .take(8)
                .find(|text| text.trim_end().ends_with('{') && text.contains('('))
                .map(|text| text.trim_end().trim_end_matches('{').trim_end().to_owned())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.open_editor(Edit::SetType(named), line, None, &start, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_editor(
        &mut self,
        edit: Edit,
        line: usize,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        was: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text.to_owned()));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.save_editor(window, cx),
            InputEvent::Change => {
                if let Some(editor) = this.editor.as_mut() {
                    editor.error = None;
                    // Its "was …" line comes and goes with what is typed.
                    this.list.remeasure();
                    cx.notify();
                }
            }
            _ => {}
        })];
        self.hide_hover(cx);
        self.selected = Some(line);
        self.editor = Some(Editor { edit, line, range, input, was, also: None, error: None, saving: false, _subscriptions: subscriptions });
        self.reveal(line, cx);
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.take().is_some() {
            self.edit_task = None;
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    /// Enter in the field: write it through the engine as yours, then
    /// read the C again.
    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_mut() else { return };
        if editor.saving {
            return;
        }
        let value = editor.input.read(cx).value().trim().to_owned();
        if matches!(editor.edit, Edit::Rename(_)) && !edit::valid_name(&value) {
            editor.error = Some("A name is letters, digits and _, without spaces.".into());
            cx.notify();
            return;
        }
        if matches!(editor.edit, Edit::SetType(_)) && value.is_empty() {
            self.close_editor(window, cx);
            return;
        }
        // A bookmark's note is the bookmark's own text: no engine edit.
        if let Edit::Bookmark(address) = editor.edit {
            if !value.is_empty() {
                let key = self.key;
                self.learn.update(cx, |learn, cx| learn.add_bookmark(key, address, &value, cx)).detach();
            }
            self.close_editor(window, cx);
            return;
        }
        let Some((client, binary_id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let (tool, arguments) = match &editor.edit {
            Edit::SetType(named) => ("apply_type", edit::apply_type_arguments(&binary_id, named, &value)),
            other => {
                let Some(edit) = edit::annotate_edit(other, &value) else { return };
                (
                    "annotate",
                    dove_binary::wire::annotations::annotate_arguments(
                        &binary_id,
                        vec![edit],
                        dove_binary::wire::annotations::By::User,
                        None,
                    ),
                )
            }
        };
        editor.saving = true;
        let executor = cx.background_executor().clone();
        self.edit_task = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = fetch::call(&client, tool, arguments, &executor, |_| {}).await;
            let _ = this.update_in(cx, |this, window, cx| match reply.and_then(|reply| written(&reply)) {
                Ok(()) => {
                    this.close_editor(window, cx);
                    let key = this.key;
                    this.learn.update(cx, |learn, cx| learn.refresh(key, cx));
                    this.reload(cx);
                }
                Err(message) => {
                    if let Some(editor) = this.editor.as_mut() {
                        editor.saving = false;
                        editor.error = Some(message);
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    // ---- Hover card ----

    /// The pointer is on `span` of `line` (or left the line's text).
    fn pointer_on(&mut self, line: usize, at: Option<usize>, cx: &mut Context<Self>) {
        let span = at.and_then(|at| {
            let pseudo = self.lines().get(line)?;
            style::spans(pseudo).into_iter().find(|span| span.range.contains(&at) && span.token.is_some())
        });
        let same =
            self.pointer.as_ref().map(|(at, span)| (*at, span.range.clone())) == span.as_ref().map(|span| (line, span.range.clone()));
        if same {
            return;
        }
        if span.is_none() && self.pointer.as_ref().is_some_and(|(at, _)| *at != line) {
            return;
        }
        self.pointer = span.map(|span| (line, span));
        let target = self.pointer.as_ref().and_then(|(line, span)| Some((*line, span.range.clone(), span.target?)));
        match target {
            Some((line, range, address)) if self.editor.is_none() && self.menu.is_none() && self.is_native() => {
                if self.hover.as_ref().is_some_and(|hover| hover.line == line && hover.range == range) {
                    return;
                }
                let shown = self.hover.as_ref().is_some_and(|hover| hover.shown);
                self.hover = Some(Hover { line, range, address, data: None, users: None, shown: false, on_card: false });
                self.hover_task = Some(cx.spawn(async move |this, cx| {
                    if !shown {
                        cx.background_executor().timer(HOVER_DELAY).await;
                    }
                    let _ = this.update(cx, |this, cx| this.show_hover(cx));
                }));
                cx.notify();
            }
            _ => self.linger_hover(cx),
        }
    }

    /// The pointer left the name: the card goes unless the pointer is on
    /// it.
    fn linger_hover(&mut self, cx: &mut Context<Self>) {
        if self.hover.is_none() {
            return;
        }
        self.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_LINGER).await;
            let _ = this.update(cx, |this, cx| {
                if !this.hover.as_ref().is_some_and(|hover| hover.on_card) {
                    this.hide_hover(cx);
                }
            });
        }));
    }

    fn hide_hover(&mut self, cx: &mut Context<Self>) {
        if self.hover.take().is_some() {
            self.hover_task = None;
            cx.notify();
        }
    }

    /// Show the card and ask what is at its address and who uses it.
    fn show_hover(&mut self, cx: &mut Context<Self>) {
        let Some(hover) = self.hover.as_mut() else { return };
        hover.shown = true;
        let address = hover.address;
        cx.notify();
        let Some((client, binary_id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let reference = BinaryRef::Id(binary_id);
        let executor = cx.background_executor().clone();
        // The name is on a line of this function: it uses it, whatever the
        // engine's reference index has read so far.
        let own: Option<String> = self.summary().and_then(|summary| summary.name).map(|name| name.to_string());
        self.hover_task = Some(cx.spawn(async move |this, cx| {
            let data = fetch::call(&client, "resolve_data", data_at::arguments(&reference, address), &executor, |_| {})
                .await
                .and_then(|reply| DataAt::parse(&reply).map_err(SharedString::from));
            let _ = this.update(cx, |this, cx| {
                if let Some(hover) = this.hover.as_mut().filter(|hover| hover.address == address) {
                    hover.data = Some(data);
                    this.list.remeasure();
                    cx.notify();
                }
            });
            let users = fetch::call(&client, "xrefs", XrefTarget::Address(address).arguments(&reference, 0, 64), &executor, |_| {})
                .await
                .ok()
                .and_then(|reply| XrefPage::parse(&reply).ok())
                .map(|page| {
                    let mut names: Vec<String> = Vec::new();
                    for name in page.rows.iter().filter_map(|row| row.function_label()) {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                    // Rows the engine could not place in a function still
                    // count as uses.
                    let places = page.total.unwrap_or(page.rows.len()).max(page.rows.len());
                    (names, places)
                })
                .map(|(mut names, places)| {
                    if let Some(own) = &own
                        && !names.contains(own)
                    {
                        names.insert(0, own.clone());
                    }
                    let places = places.max(names.len());
                    (names, places)
                });
            let _ = this.update(cx, |this, cx| {
                if let Some(hover) = this.hover.as_mut().filter(|hover| hover.address == address) {
                    hover.users = users;
                    this.list.remeasure();
                    cx.notify();
                }
            });
        }));
    }

    // ---- Folding ----

    /// Fold the block opened at `line`, or unfold the fold there.
    fn toggle_fold(&mut self, line: usize, cx: &mut Context<Self>) {
        if let Some(index) = self.folds.iter().position(|fold| *fold.start() == line) {
            self.folds.remove(index);
        } else {
            let texts: Vec<&str> = self.lines().iter().map(PseudoLine::shown).collect();
            let Some(block) = fold::block_at(&texts, line) else { return };
            // A fold holds the folds inside it.
            self.folds.retain(|fold| !(block.contains(fold.start()) && block.contains(fold.end())));
            if self.folds.iter().any(|fold| fold.contains(block.start())) {
                return;
            }
            self.folds.push(block);
            self.folds.sort_by_key(|fold| *fold.start());
            if self.selected.is_some_and(|selected| self.folds.iter().any(|fold| fold.contains(&selected) && *fold.start() != selected)) {
                self.selected = Some(line);
            }
        }
        cx.notify();
    }

    // ---- The menu (state 10) ----

    fn open_menu(&mut self, line: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let token = self.pointer.clone().filter(|(at, _)| *at == line).map(|(_, span)| span);
        self.caret = token.as_ref().map(|span| (line, span.range.clone()));
        if self.selected != Some(line) {
            self.evidence = false;
        }
        self.select_line(line, cx);
        self.hide_hover(cx);
        let named = token.as_ref().and_then(|span| self.named(line, span));
        let native = self.is_native();
        let address = self.subject_address();
        let [origin, uses, _] = self.flow_questions(line, token.as_ref());
        // As the keymap has them: "⌘ D" on macOS.
        let keys = |action: &dyn Action| crate::palette::keys_for(action, cx).unwrap_or_default();
        let (tab, bookmark, copy) = (keys(&crate::binary::ToggleCodeAssembly), keys(&ToggleBookmark), keys(&CopyAddress));
        let view = cx.entity().downgrade();
        let act = move |f: fn(&mut CodeView, &mut Window, &mut Context<CodeView>)| {
            let view = view.clone();
            move |window: &mut Window, cx: &mut App| {
                let _ = view.update(cx, |this, cx| f(this, window, cx));
            }
        };
        let items = vec![
            MenuItem::new("Rename…")
                .icon(IconName::Pencil)
                .kbd("N")
                .disabled(!native)
                .on_select(act(|this, window, cx| this.rename(window, cx))),
            MenuItem::new("Comment…")
                .icon(IconName::MessageSquare)
                .kbd(";")
                .disabled(!native)
                .on_select(act(|this, window, cx| this.comment(window, cx))),
            MenuItem::new("Set type…")
                .icon(IconName::Type)
                .kbd("Y")
                .disabled(!native || (named.is_none() && token.is_some()))
                .on_select(act(|this, window, cx| this.set_type(window, cx))),
            MenuItem::separator(),
            MenuItem::new("References")
                .icon(IconName::ListTree)
                .kbd("X")
                .disabled(!native || address.is_none())
                .on_select(act(|this, window, cx| this.references(window, cx))),
            MenuItem::new("Where does this come from?")
                .icon(IconName::CornerUpLeft)
                .disabled(!native || origin.is_none())
                .on_select(act(|this, window, cx| this.ask_flow(0, window, cx))),
            MenuItem::new("Where does it go?")
                .icon(IconName::ArrowDownRight)
                .disabled(!native || uses.is_none())
                .on_select(act(|this, window, cx| this.ask_flow(1, window, cx))),
            MenuItem::new("Values passed by callers")
                .icon(IconName::Import)
                .disabled(!native)
                .on_select(act(|this, window, cx| this.ask_flow(2, window, cx))),
            MenuItem::separator(),
            MenuItem::new("Show in Assembly").icon(IconName::Cpu).kbd(tab).disabled(!native).on_select(act(|this, window, cx| {
                let address = this.selected.and_then(|line| this.line_address(line));
                this.show_in(address, Box::new(ShowAssembly), window, cx)
            })),
            MenuItem::new("Show in Graph").icon(IconName::Workflow).disabled(!native).on_select(act(|this, window, cx| {
                let address = this.selected.and_then(|line| this.line_address(line));
                this.show_in(address, Box::new(ShowGraph), window, cx)
            })),
            MenuItem::new("Show bytes").icon(IconName::Binary).disabled(!native).on_select(act(|this, window, cx| {
                let address = this.subject_address();
                this.show_in(address, Box::new(ShowBytes), window, cx)
            })),
            MenuItem::separator(),
            MenuItem::new("Bookmark")
                .icon(IconName::Bookmark)
                .kbd(bookmark)
                .disabled(!native)
                .on_select(act(|this, _, cx| this.bookmark(cx))),
            MenuItem::new("Copy address")
                .icon(IconName::Copy)
                .kbd(copy)
                .disabled(address.is_none())
                .on_select(act(|this, _, cx| this.copy_address(cx))),
            MenuItem::separator(),
            MenuItem::new("Ask AI about this").ai().on_select(act(|this, window, cx| {
                let address = this.subject_address();
                this.show_in(address, Box::new(AskAboutFunction), window, cx)
            })),
        ];
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopLeft, window, cx).width(300.));
        let subscription = cx.subscribe(&menu, |this, _, _: &MenuEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    // ---- Keys ----

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.editor.is_some() {
            if keystroke.key == "escape" {
                cx.stop_propagation();
                self.close_editor(window, cx);
            }
            return;
        }
        let modifiers = keystroke.modifiers;
        if modifiers.control && modifiers.shift && keystroke.key == "c" {
            cx.stop_propagation();
            self.copy_address(cx);
            return;
        }
        if modifiers.modified() {
            return;
        }
        match keystroke.key.as_str() {
            "escape" if self.hover.is_some() => {
                cx.stop_propagation();
                self.hide_hover(cx);
            }
            // The clicked line's card goes; the line stays selected.
            "escape" if self.evidence => {
                cx.stop_propagation();
                self.evidence = false;
                cx.notify();
            }
            "down" => {
                cx.stop_propagation();
                self.move_selection(true, cx);
            }
            "up" => {
                cx.stop_propagation();
                self.move_selection(false, cx);
            }
            _ => {}
        }
    }

    /// ↓ / ↑ (and F8): the next or previous line shown, over folds.
    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.lines().len();
        if count == 0 {
            return;
        }
        let visible =
            |line: usize, folds: &[RangeInclusive<usize>]| !folds.iter().any(|fold| fold.contains(&line) && *fold.start() != line);
        let next = match (down, self.selected) {
            (true, Some(line)) => (line + 1..count).find(|line| visible(*line, &self.folds)).unwrap_or(line),
            (false, Some(line)) => (0..line).rev().find(|line| visible(*line, &self.folds)).unwrap_or(line),
            (_, None) => 0,
        };
        self.select_line(next, cx);
        if let Some(address) = self.line_address(next).filter(|_| self.is_native()) {
            self.session.update(cx, |session, cx| session.select(self.key, address, cx));
        }
        self.reveal(next, cx);
    }

    /// F7: into the call on the selected line (its callee at its entry),
    /// else the next line. Nothing runs.
    fn step_into(&mut self, cx: &mut Context<Self>) {
        let callee = self.selected.and_then(|line| {
            let pseudo = self.lines().get(line)?;
            let span = style::spans(pseudo).into_iter().find(|span| {
                span.target.is_some()
                    && span.token.and_then(|token| pseudo.tokens.get(token)).is_some_and(|token| token.kind == TokenKind::Function)
            })?;
            Some((line, span.range))
        });
        match callee {
            Some(caret) => {
                self.caret = Some(caret);
                self.follow(cx);
            }
            None => self.move_selection(true, cx),
        }
    }
    // ---- Rows ----

    /// The line the agent's bar sits above: the first with a renamed
    /// token, else the first after the `// assumes:` comment.
    fn hunk_line(&self, cx: &App) -> Option<usize> {
        if !self.is_native() || !self.hunk_bar {
            return None;
        }
        let learn = self.learn.read(cx);
        learn.hunk(self.key, self.function())?;
        let lines = self.lines();
        let renamed = lines.iter().position(|line| {
            style::spans(line)
                .iter()
                .any(|span| self.learn_token(line, span).is_some_and(|token| learn.renamed(self.key, &token).is_some()))
        });
        renamed.or_else(|| lines.iter().position(|line| !line.shown().trim_start().starts_with("//"))).or(Some(0))
    }

    fn compute_rows(&self, cx: &App) -> Vec<Row> {
        let count = self.lines().len();
        let mut rows = Vec::with_capacity(count + 4);
        let hunk = self.hunk_line(cx);
        // The string you came from (B1) has its card under its use.
        let card = self.evidence || self.string_use(cx).is_some();
        let mut line = 0;
        while line < count {
            if let Some(index) = self.folds.iter().position(|fold| *fold.start() == line) {
                if hunk == Some(line) {
                    rows.push(Row::Hunk);
                }
                rows.push(Row::Fold(index));
                line = *self.folds[index].end() + 1;
                continue;
            }
            if hunk == Some(line) {
                rows.push(Row::Hunk);
            }
            rows.push(Row::Line(line));
            if self.editor.as_ref().is_some_and(|editor| editor.line == line) {
                rows.push(Row::Editor(line));
            } else if self.hover.as_ref().is_some_and(|hover| hover.shown && hover.line == line) {
                rows.push(Row::Hover(line));
            }
            if card && self.selected == Some(line) && self.is_native() && !self.lines()[line].cited().is_empty() {
                rows.push(Row::Evidence(line));
            }
            if let Some(look) = self.looks.get(&line) {
                rows.extend((0..look.below.len()).map(|index| Row::Below(line, index)));
            }
            line += 1;
        }
        rows
    }

    /// Bring the list's rows up to date, keeping the measured heights of
    /// the rows before the first change.
    fn sync_rows(&mut self, cx: &App) {
        let rows = self.compute_rows(cx);
        if rows == self.rows {
            return;
        }
        let same = self.rows.iter().zip(&rows).take_while(|(old, new)| old == new).count();
        self.list.splice(same..self.rows.len(), rows.len() - same);
        self.rows = rows;
    }

    /// The gutter's columns: address (with markers: narrower), marker,
    /// number.
    fn gutter(&self, markers: bool) -> (f32, f32, f32) {
        let number = if markers { MARKED_NUMBER_WIDTH } else { NUMBER_WIDTH };
        let address = match (self.show_addresses, markers) {
            (false, _) => 0.,
            (true, true) => MARKED_ADDRESS_WIDTH,
            (true, false) => ADDRESS_WIDTH,
        };
        (address, if markers { MARKER_WIDTH } else { 0. }, number)
    }

    /// Where the code starts, from the row's left edge.
    fn code_left(&self, markers: bool) -> f32 {
        let (address, marker, number) = self.gutter(markers);
        address + marker + number + BAR_WIDTH + BAR_GAP
    }

    fn render_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(row) = self.rows.get(index).copied() else { return div().into_any_element() };
        let markers = self.decorations.has_markers();
        match row {
            Row::Hunk => self.render_hunk(markers, &t, cx),
            Row::Line(line) => self.render_line(line, markers, &t, window, cx),
            Row::Editor(line) => self.render_editor(line, markers, &t, cx),
            Row::Hover(line) => self.render_hover(line, markers, &t, cx),
            Row::Evidence(line) => self.render_evidence(line, markers, &t, cx),
            Row::Below(line, below) => {
                let view = self.looks.get(&line).and_then(|look| look.below.get(below).cloned());
                div().w_full().pl(px(self.code_left(markers))).children(view).into_any_element()
            }
            Row::Fold(fold) => self.render_fold(fold, markers, &t, cx),
        }
    }

    fn render_line(&mut self, index: usize, markers: bool, t: &Tokens, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(line) = self.lines().get(index).cloned() else { return div().into_any_element() };
        let look = self.looks.get(&index).cloned();
        let selected = self.selected == Some(index);
        let unmodeled = self.unmodeled.get(&index);
        let (text, spans) = match unmodeled {
            Some(instructions) if !instructions.is_empty() => unmodeled_text(&line, instructions),
            _ => (SharedString::from(line.shown().to_owned()), style::spans(&line)),
        };
        let learn = self.learn.read(cx);
        let mut renamed = false;
        let hovered = self.hover.as_ref().filter(|hover| hover.line == index).map(|hover| hover.range.clone());
        let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = spans
            .iter()
            .map(|span| {
                let pink = self.learn_token(&line, span).is_some_and(|token| learn.renamed(self.key, &token).is_some());
                renamed |= pink;
                let background = if hovered.as_ref() == Some(&span.range) {
                    Some(with_alpha(t.accent, 0x40))
                } else if pink {
                    Some(with_alpha(t.pink, 0x33))
                } else {
                    None
                };
                let color = if pink { Class::Name.color(t) } else { span.class.color(t) };
                let color = if hovered.as_ref() == Some(&span.range) { t.text } else { color };
                (span.range.clone(), HighlightStyle { color: Some(color), background_color: background, ..HighlightStyle::default() })
            })
            .collect();
        let editing = self
            .editor
            .as_ref()
            .filter(|editor| editor.line == index)
            .and_then(|editor| Some((editor.range.clone()?, editor.input.clone())));
        let code: AnyElement = match editing {
            Some((range, input)) => {
                let before: SharedString = text[..range.start].to_owned().into();
                let after: SharedString = text[range.end..].to_owned().into();
                // As wide as the name typed (state 13's fill_encoding_list)
                // and a little more: a key typed at the end lands before the
                // field widens, and must not scroll the name out of it.
                let typed = input.read(cx).value().chars().count().max(range.len()) + 3;
                let width = (self.char_width * typed as f32 + px(8.)).max(px(120.));
                let shift = |ranges: &[(std::ops::Range<usize>, HighlightStyle)], from: usize, to: usize| {
                    ranges
                        .iter()
                        .filter(|(range, _)| range.start >= from && range.end <= to)
                        .map(|(range, style)| (range.start - from..range.end - from, *style))
                        .collect::<Vec<_>>()
                };
                h_flex()
                    .child(StyledText::new(before).with_highlights(shift(&highlights, 0, range.start)))
                    .child(
                        div()
                            .h(px(ROW))
                            .px(px(4.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .bg(with_alpha(gpui_kit::black(), 0x66))
                            .border_1()
                            .border_color(t.accent)
                            .w(width)
                            .child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(CODE_SIZE)).text_color(t.text)),
                    )
                    .child(StyledText::new(after).with_highlights(shift(&highlights, range.end, text.len())))
                    .into_any_element()
            }
            None => {
                let view = cx.entity().downgrade();
                InteractiveText::new(("binary-code-text", index), StyledText::new(text).with_highlights(highlights))
                    .on_hover(move |at, _, _, cx| {
                        let _ = view.update(cx, |this, cx| this.pointer_on(index, at, cx));
                    })
                    .into_any_element()
            }
        };
        let amber = unmodeled.is_some();
        let (address_width, marker_width, number_width) = self.gutter(markers);
        let native = self.is_native();
        let address = self.line_address(index).map(|address| gutter_address(address, native));
        let address_color = match (look.as_ref().and_then(|look| look.emphasis), selected) {
            (Some(color), _) => color,
            (None, true) => t.syntax.address_selected,
            (None, false) => t.syntax.address,
        };
        let lit = selected || look.as_ref().is_some_and(|look| look.emphasis.is_some());
        let bar = if amber { Some(t.yellow) } else { look.as_ref().and_then(|look| look.bar).or(renamed.then_some(t.pink)) };
        // A line its source marks as where you are (the paused line, C3)
        // keeps that colour, selected or not.
        let marked = look.as_ref().filter(|look| look.quiet).and_then(|look| look.background);
        let background = if marked.is_some() {
            marked
        } else if selected {
            Some(with_alpha(t.accent, 0x29))
        } else if amber {
            Some(with_alpha(t.yellow, 0x1a))
        } else {
            look.as_ref().and_then(|look| look.background)
        };
        let texts: Vec<&str> = self.lines().iter().map(PseudoLine::shown).collect();
        let block = fold::block_at(&texts, index);
        let pad = if markers { 8. } else { 10. };
        let badges = look.as_ref().map(|look| look.badges.clone()).unwrap_or_default();
        let inline = look.as_ref().map(|look| look.inline.clone()).unwrap_or_default();
        let marker = look.as_ref().and_then(|look| look.marker);
        h_flex()
            .id(("binary-code-line", index))
            .h(px(ROW))
            .w_full()
            .flex_none()
            .font_family(t.mono_font.clone())
            .whitespace_nowrap()
            .when_some(background, |row, color| row.bg(color))
            .when(address_width > 0., |row| {
                row.child(
                    h_flex()
                        .flex_none()
                        .w(px(address_width))
                        .h_full()
                        .justify_end()
                        .pr(px(pad))
                        .text_size(px(11.))
                        .text_color(address_color)
                        .children(address),
                )
            })
            .when(markers, |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(px(marker_width))
                        .h_full()
                        .flex()
                        .items_center()
                        .pl(px(3.))
                        .children(marker.map(|color| div().size(px(10.)).rounded_full().bg(color))),
                )
            })
            .child(
                h_flex()
                    .id(("binary-code-number", index))
                    .flex_none()
                    .w(px(number_width))
                    .h_full()
                    .justify_end()
                    .pr(px(pad))
                    .text_size(px(11.5))
                    .text_color(if lit { t.text_secondary } else { t.line_number })
                    .child(format!("{:02}", index + 1))
                    .when_some(block, |number, block| {
                        let label: SharedString = format!("Fold lines {}\u{2013}{}", block.start() + 1, block.end() + 1).into();
                        number.cursor_pointer().managed_tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx)).on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_fold(index, cx);
                            }),
                        )
                    }),
            )
            .child(div().flex_none().w(px(BAR_WIDTH)).h_full().when_some(bar, |bar, color| bar.bg(color)))
            .child(div().flex_none().w(px(BAR_GAP)))
            .child(
                div().flex_1().min_w_0().h_full().overflow_hidden().child(
                    h_flex()
                        .h_full()
                        .ml(-self.scroll_x)
                        .text_size(px(CODE_SIZE))
                        .line_height(px(TEXT_LINE))
                        .text_color(t.code_text)
                        .child(code)
                        .children(inline.into_iter().map(|value| {
                            div().flex_none().pl(px(30.)).text_size(px(11.5)).text_color(t.syntax.address_selected).child(value)
                        })),
                ),
            )
            .children((!badges.is_empty()).then(|| {
                h_flex().flex_none().gap(px(6.)).pl(px(14.)).pr(px(14.)).children(badges.into_iter().map(|badge| render_badge(badge, t)))
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| this.click_line(index, event, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_menu(index, event.position, window, cx);
                }),
            )
            .into_any_element()
    }

    fn render_hunk(&self, markers: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(hunk) = self.learn.read(cx).hunk(self.key, self.function()) else { return div().into_any_element() };
        let (key, function) = (self.key, self.function());
        let undo_learn = self.learn.clone();
        let keep_learn = self.learn.clone();
        let keep_keys = crate::palette::keys_for(&KeepHere, cx);
        h_flex()
            .id("binary-code-hunk")
            .h(px(26.))
            .w_full()
            .flex_none()
            .gap(px(8.))
            .pl(px(self.code_left(markers)))
            .pr(px(12.))
            .bg(with_alpha(t.pink, 0x1a))
            .child(Icon::new(IconName::Pencil).size(px(11.27)).text_color(t.pink))
            .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(hunk.words.clone()))
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child("waiting for you"))
            .child(div().flex_1())
            .child(
                div()
                    .id("binary-code-undo")
                    .flex_none()
                    .px(px(9.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(t.veil(0x1f))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child("Undo")
                    .on_click(move |_, _, cx| {
                        undo_learn.update(cx, |learn, cx| learn.undo_hunk(key, function, cx)).detach();
                    }),
            )
            .child(
                h_flex()
                    .id("binary-code-keep")
                    .flex_none()
                    .gap(px(6.))
                    .px(px(9.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(t.text)
                    .cursor_pointer()
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.chrome_bg).child("Keep"))
                    .when_some(keep_keys, |keep, keys| {
                        keep.child(div().font_family(t.mono_font.clone()).text_size(px(10.)).text_color(t.line_number).child(keys))
                    })
                    .on_click(move |_, _, cx| {
                        keep_learn.update(cx, |learn, cx| learn.keep_hunk(key, function, cx)).detach();
                    }),
            )
            .into_any_element()
    }

    fn render_fold(&self, index: usize, markers: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(fold) = self.folds.get(index).cloned() else { return div().into_any_element() };
        let texts: Vec<&str> = self.lines()[fold.clone()].iter().map(PseudoLine::shown).collect();
        let at_end = *fold.end() + 2 >= self.lines().len() && self.decompilation.as_ref().is_some_and(Decompilation::is_whole);
        let words = fold::summary(fold.start() + 1, fold.end() + 1, &texts, at_end);
        let start = *fold.start();
        h_flex()
            .h(px(22.))
            .w_full()
            .flex_none()
            .pl(px(self.code_left(markers)))
            .child(
                h_flex()
                    .id(("binary-code-fold", start))
                    .flex_none()
                    .gap(px(6.))
                    .pl(px(6.))
                    .pr(px(8.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(t.veil(0x0d))
                    .cursor_pointer()
                    .hover(|pill| pill.bg(t.veil(0x14)))
                    .child(Icon::new(IconName::ChevronRight).size(px(10.)).text_color(t.text_muted))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(words))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_fold(start, cx))),
            )
            .into_any_element()
    }

    /// The card of the line that uses the string you came from (B1): the
    /// string, where it is, its bytes.
    fn render_string_card(&self, string: &StringUse, markers: bool, t: &Tokens) -> AnyElement {
        let bytes = self.string_bytes.as_ref().filter(|(at, _)| *at == string.address).map(|(_, bytes)| {
            let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            fetch::spaced_bytes(&digits, STRING_CARD_BYTES)
        });
        let tag = |label: SharedString| {
            div()
                .flex_none()
                .px(px(5.))
                .rounded(px(4.))
                .bg(t.veil(0x12))
                .font_family(t.ui_font.clone())
                .text_size(px(10.5))
                .text_color(t.text_muted)
                .child(label)
        };
        div()
            .w_full()
            .flex_none()
            .pt(px(4.))
            .pr(px(14.))
            .pb(px(8.))
            .pl(px(self.code_left(markers)))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(5.))
                    .pt(px(9.))
                    .px(px(12.))
                    .pb(px(10.))
                    .rounded(px(8.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.veil(0x1a))
                    .shadow(vec![t.nest_card_shadow.clone()])
                    .child(
                        h_flex()
                            .h(px(16.))
                            .w_full()
                            .gap(px(10.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .child(Icon::new(IconName::Quote).size(px(13.)).text_color(t.text_muted))
                            .child(div().flex_none().text_color(t.link).child(hex(string.address)))
                            .child(div().min_w_0().truncate().text_color(t.syntax.string).child(string.literal.clone()))
                            .child(div().flex_1())
                            .child(tag(string.encoding.clone()))
                            .children(string.section.clone().map(tag)),
                    )
                    .children(
                        bytes.map(|bytes| div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(bytes)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("Read from the file: {} bytes at this address.", string.size)),
                    ),
            )
            .into_any_element()
    }

    fn render_evidence(&self, index: usize, markers: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        if let Some(string) = self.string_use(cx).filter(|_| self.selected == Some(index)) {
            return self.render_string_card(&string, markers, t);
        }
        // A line its source marks says where you are without a card (the
        // paused line).
        if self.looks.get(&index).is_some_and(|look| look.quiet) {
            return div().into_any_element();
        }
        let Some(line) = self.lines().get(index) else { return div().into_any_element() };
        let cited = line.cited();
        let decompilation = self.decompilation.as_ref();
        let x64 = self.session.read(cx).get(self.key).is_none_or(|binary| binary.is_x64());
        let mut jump_line = None;
        let rows = cited.iter().enumerate().map(|(row, span)| {
            let address = span.address;
            let instruction = self.instructions.get(&address);
            let target_line = instruction
                .and_then(|instruction| instruction.target.as_ref())
                .filter(|target| !target.is_call())
                .and_then(|target| decompilation?.line_citing(target.address));
            if jump_line.is_none() {
                jump_line = target_line;
            }
            // As the Assembly view writes it (`cmp rax, -1`), a jump's
            // target by its address (`je 0x14000cb4b`, A3).
            let runs = instruction.map(|instruction| {
                let target = instruction.target.as_ref();
                super::assembly::format::runs(
                    &super::assembly::format::Shown {
                        text: &instruction.text,
                        address,
                        size: instruction.size,
                        x64,
                        target: target.map(|target| target.address),
                        target_name: target.filter(|target| target.is_call()).and_then(|target| target.name.as_deref()),
                    },
                    &|value| Some(hex(value)),
                )
            });
            let (mnemonic, mnemonic_color) = match runs.as_ref().and_then(|runs| runs.first()) {
                Some((run, text)) => (text.clone(), super::assembly::format::run_color(*run, t)),
                None => ("…".to_owned(), t.syntax.keyword),
            };
            let (operands, highlights) = runs.as_deref().map(|runs| super::assembly::format::operands(runs, t)).unwrap_or_default();
            let operands: SharedString = operands.into();
            h_flex()
                .h(px(16.))
                .w_full()
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .child(
                    div()
                        .flex_none()
                        .w(px(23.))
                        .when(row == 0, |ic| ic.child(Icon::new(IconName::Cpu).size(px(13.)).text_color(t.text_muted))),
                )
                .child(
                    div()
                        .id(("binary-code-card-address", row))
                        .flex_none()
                        .w(px(106.))
                        .text_color(t.link)
                        .cursor_pointer()
                        .child(hex(address))
                        .on_click(cx.listener(move |this, _, window, cx| this.show_in(Some(address), Box::new(ShowAssembly), window, cx))),
                )
                .child(div().flex_none().w(px(152.)).text_color(t.text_muted).child(fetch::spaced_bytes(&span.bytes, 8)))
                .child(div().flex_none().w(px(42.)).text_color(mnemonic_color).child(mnemonic))
                .child(div().flex_none().child(StyledText::new(operands).with_highlights(highlights)))
                .children(target_line.map(|line| {
                    div()
                        .flex_none()
                        .font_family(t.ui_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(format!("   to line {}", line + 1))
                }))
                .into_any_element()
        });
        let rows: Vec<AnyElement> = rows.collect();
        let address = line.source.as_ref().map(|source| source.address).or_else(|| cited.first().map(|span| span.address));
        let link = |id: &'static str, label: SharedString, color: Hsla| {
            div().id(id).flex_none().cursor_pointer().text_color(color).hover(|style| style.underline()).child(label)
        };
        div()
            .w_full()
            .flex_none()
            .pt(px(4.))
            .pr(px(14.))
            .pb(px(8.))
            .pl(px(self.code_left(markers)))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(5.))
                    .pt(px(9.))
                    .px(px(12.))
                    .pb(px(10.))
                    .rounded(px(8.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.veil(0x1a))
                    .shadow(vec![t.nest_card_shadow.clone()])
                    .children(rows)
                    .child(div().h(px(2.)))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(style::card_note(line)))
                    .child(
                        h_flex()
                            .gap(px(14.))
                            .text_size(px(11.5))
                            .when_some(address, |links, address| {
                                links
                                    .child(link("binary-code-show-assembly", "Show in Assembly".into(), t.link).on_click(cx.listener(
                                        move |this, _, window, cx| this.show_in(Some(address), Box::new(ShowAssembly), window, cx),
                                    )))
                                    .child(link("binary-code-show-bytes", "Show bytes".into(), t.text_secondary).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.show_in(Some(address), Box::new(ShowBytes), window, cx)
                                        }),
                                    ))
                            })
                            .children(jump_line.map(|target| {
                                link("binary-code-go-to-line", format!("Go to line {}", target + 1).into(), t.text_secondary).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.select_line(target, cx);
                                        this.reveal(target, cx);
                                    }),
                                )
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_editor(&self, index: usize, markers: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.as_ref().filter(|editor| editor.line == index) else { return div().into_any_element() };
        let name = |named: &Named| match named {
            Named::Variable { identifier, .. } => identifier.clone(),
            other => editor.was.as_ref().map(ToString::to_string).unwrap_or_else(|| hex(other.address())),
        };
        let hint: String = match &editor.edit {
            Edit::Rename(named) => {
                let also = match (named, editor.also) {
                    (Named::Function(_), Some(n)) if n > 0 => {
                        format!("Also renames it in {n} {} · ", if n == 1 { "caller" } else { "callers" })
                    }
                    (Named::Global(_), Some(n)) if n > 0 => {
                        format!("Also renames it in {n} {} · ", if n == 1 { "place" } else { "places" })
                    }
                    _ => String::new(),
                };
                format!("{also}Enter to save · Esc")
            }
            Edit::Comment(address) => format!("Comment on {} · Enter to save · Esc", hex(*address)),
            Edit::FunctionComment(_) => "Comment on the function · Enter to save · Esc".to_owned(),
            Edit::SetType(Named::Function(_)) => "Its prototype, in C · Enter to apply · Esc".to_owned(),
            Edit::SetType(named) => format!("Type of {} · Enter to apply · Esc", name(named)),
            Edit::Bookmark(address) => format!("Bookmarked {} · a note for it · Enter to save · Esc", hex(*address)),
        };
        let field = editor.range.is_none().then(|| {
            h_flex()
                .h(px(24.))
                .px(px(6.))
                .rounded(px(4.))
                .bg(with_alpha(gpui_kit::black(), 0x66))
                .border_1()
                .border_color(t.accent)
                .font_family(t.mono_font.clone())
                .child(Input::new(&editor.input).appearance(false).px_0().py_0().text_size(px(12.)).text_color(t.text))
        });
        // The name before, once the field says another (state 13).
        let typed = editor.input.read(cx).value();
        let was = match &editor.edit {
            Edit::Rename(_) => editor.was.clone().filter(|was| was.as_ref() != typed.trim()),
            _ => None,
        };
        // A row, so the card is as wide as its words (state 13's hint).
        h_flex()
            .w_full()
            .flex_none()
            .items_start()
            .pt(px(6.))
            .pb(px(6.))
            .pl(px(self.code_left(markers) + 8.))
            .child(
                v_flex()
                    .flex_none()
                    .when(field.is_some(), |card| card.w(px(420.)))
                    .gap(px(4.))
                    .pt(px(9.))
                    .pb(px(9.))
                    .px(px(11.))
                    .rounded(px(8.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.veil(0x1a))
                    .children(field)
                    .children(was.map(|was| {
                        h_flex()
                            .gap(px(6.))
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child("was")
                            .child(div().font_family(t.mono_font.clone()).child(was))
                    }))
                    .child(match &editor.error {
                        Some(error) => div().text_size(px(11.5)).text_color(t.danger).child(error.clone()),
                        None => div().text_size(px(11.5)).text_color(t.text_secondary).child(hint),
                    }),
            )
            .into_any_element()
    }

    fn render_hover(&self, index: usize, markers: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(hover) = self.hover.as_ref().filter(|hover| hover.line == index) else { return div().into_any_element() };
        let token_text = self.lines().get(index).map(|line| line.shown()[hover.range.clone()].to_owned()).unwrap_or_default();
        let data = hover.data.as_ref().and_then(|data| data.as_ref().ok());
        let name = data.and_then(|data| data.name.clone()).unwrap_or(token_text);
        let icon = match data {
            Some(data) if data.code => IconName::SquareFunction,
            _ => IconName::Hash,
        };
        let fact = |key: &'static str, value: AnyElement| {
            h_flex().h(px(22.)).child(div().flex_none().w(px(120.)).text_size(px(12.)).text_color(t.text_muted).child(key)).child(value)
        };
        let mono = |text: String, color: Hsla| {
            div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(color).child(text).into_any_element()
        };
        let mut facts: Vec<AnyElement> = Vec::new();
        match &hover.data {
            None => {
                facts.push(fact("", div().text_size(px(12.)).text_color(t.text_muted).child("…").into_any_element()).into_any_element())
            }
            Some(Err(message)) => facts.push(div().text_size(px(12.)).text_color(t.text_muted).child(message.clone()).into_any_element()),
            Some(Ok(data)) => {
                if let Some(ty) = &data.declared_type {
                    // By its name, as the C names it (state 15: ENCODING, not
                    // `enum ENCODING`).
                    let named = ["enum ", "struct ", "union "].iter().find_map(|tag| ty.strip_prefix(tag)).unwrap_or(ty);
                    facts.push(fact("Type", mono(named.to_owned(), t.syntax.type_)).into_any_element());
                }
                let value = match &data.pointee {
                    Some(Pointee::Text(text)) => Some(format!("\"{text}\"")),
                    Some(Pointee::Number(number)) => Some(number.clone()),
                    Some(Pointee::Import { name, library }) => {
                        Some(library.as_ref().map_or_else(|| name.clone(), |library| format!("{name} in {library}")))
                    }
                    Some(Pointee::Named(name)) => Some(name.clone()),
                    Some(Pointee::ZeroFill) => Some("zero".to_owned()),
                    Some(Pointee::Code) | None => None,
                };
                let bytes = data.bytes.as_deref().map(|bytes| fetch::spaced_bytes(bytes, 8));
                let in_file = match (bytes, value) {
                    (Some(bytes), Some(value)) => Some(format!("{bytes} · {value}")),
                    (Some(bytes), None) => Some(bytes),
                    (None, value) => value,
                };
                if let Some(in_file) = in_file.filter(|_| !data.code) {
                    facts.push(fact("In the file", mono(in_file, t.text)).into_any_element());
                }
            }
        }
        if let Some((users, places)) = &hover.users {
            let shown = users.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            let text = match (users.len(), *places) {
                (_, 0) => "nothing found".to_owned(),
                (0, 1) => "1 place".to_owned(),
                (0, places) => format!("{places} places"),
                (n, _) if n <= 3 => shown,
                (n, _) => format!("{shown} and {} more", n - 3),
            };
            facts.push(fact("Used by", div().text_size(px(12.)).text_color(t.text).child(text).into_any_element()).into_any_element());
        }
        let address = hover.address;
        let section = data.and_then(|data| data.section.clone());
        div()
            .id("binary-code-hover")
            .w_full()
            .flex_none()
            .pt(px(6.))
            .pb(px(6.))
            .pl(px(self.code_left(markers) + 8.))
            .on_hover(cx.listener(|this, on: &bool, _, cx| {
                if let Some(hover) = this.hover.as_mut() {
                    hover.on_card = *on;
                }
                if !*on {
                    this.linger_hover(cx);
                }
            }))
            .child(
                v_flex()
                    .w(px(415.))
                    .gap(px(6.))
                    .pt(px(11.))
                    .pb(px(11.))
                    .px(px(13.))
                    .rounded(px(8.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.veil(0x1a))
                    .shadow(vec![t.nest_card_shadow.clone()])
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(Icon::new(icon).size(px(13.)).text_color(t.text_muted))
                            .child(div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.syntax.function).child(name))
                            .children(section.map(|section| {
                                div()
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .bg(t.veil(0x12))
                                    .text_size(px(10.5))
                                    .text_color(t.text_muted)
                                    .child(section)
                            })),
                    )
                    .children(facts)
                    .child(
                        h_flex()
                            .gap(px(12.))
                            .text_size(px(11.5))
                            .child(
                                div().id("binary-code-hover-references").cursor_pointer().text_color(t.link).child("References").on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.hide_hover(cx);
                                        this.show_in(Some(address), Box::new(ShowReferences), window, cx)
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .id("binary-code-hover-bytes")
                                    .cursor_pointer()
                                    .text_color(t.text_secondary)
                                    .child("Show bytes")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.hide_hover(cx);
                                        this.show_in(Some(address), Box::new(ShowBytes), window, cx)
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn scroll_sideways(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(ROW));
        let dx = if delta.x != px(0.) {
            delta.x
        } else if event.modifiers.shift {
            delta.y
        } else {
            px(0.)
        };
        if dx == px(0.) {
            return;
        }
        let viewport = self.viewport.get().size.width;
        let content = self.char_width * self.longest as f32 + px(self.code_left(self.decorations.has_markers()) + 40.);
        let most = (content - viewport).max(px(0.));
        let next = (self.scroll_x - dx).clamp(px(0.), most);
        if next != self.scroll_x {
            self.scroll_x = next;
            cx.stop_propagation();
            cx.notify();
        }
    }
}

/// The C leaves something out: the pseudocode's coverage says so (the
/// analysis of the graph being partial does not make the C partial), or,
/// without a coverage status, the answer does.
fn is_partial(decompilation: &Decompilation) -> bool {
    match decompilation.coverage_status {
        Status::Missing => decompilation.status == Status::Partial,
        ref coverage => *coverage == Status::Partial,
    }
}

/// Whether an `annotate` or `apply_type` reply saved what was asked.
fn written(reply: &Value) -> Result<(), SharedString> {
    match reply["status"].as_str() {
        Some("applied" | "unchanged" | "partial") => Ok(()),
        _ => match dove_binary::wire::annotations::parse_written(reply) {
            dove_binary::wire::annotations::Written::Applied(_) => Ok(()),
            dove_binary::wire::annotations::Written::Refused(message) => Err(message.into()),
        },
    }
}

/// The lines that stand for instructions the C does not model
/// (`__opaque(…)`), with those instructions where the engine lists them.
fn unmodeled_lines(decompilation: &Decompilation) -> HashMap<usize, Vec<(u64, String)>> {
    let listed: Vec<(u64, String)> = decompilation
        .unmodeled
        .iter()
        .filter_map(|row| {
            let (address, text) = row.split_once(' ').unwrap_or((row, ""));
            Some((dove_binary::wire::parse_address(&serde_json::json!(address))?, text.trim().to_owned()))
        })
        .collect();
    decompilation
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.shown().contains("__opaque("))
        .map(|(index, line)| (index, listed.iter().filter(|(address, _)| line.cites(*address)).cloned().collect()))
        .collect()
}

/// An unmodelled line as state 06 writes it:
/// `/* not modeled: 0x1a33c  fmla v0.s, v1.s, v2.s */`.
fn unmodeled_text(line: &PseudoLine, instructions: &[(u64, String)]) -> (SharedString, Vec<Span>) {
    let shown = line.shown();
    let indent = &shown[..shown.len() - shown.trim_start().len()];
    let mut text = format!("{indent}/* not modeled: ");
    let mut spans = Vec::new();
    for (index, (address, instruction)) in instructions.iter().enumerate() {
        if index > 0 {
            text.push_str("; ");
        }
        let start = text.len();
        text.push_str(&hex(*address));
        spans.push(Span { range: start..text.len(), class: Class::Number, token: None, target: None, renamed_from: None });
        text.push_str("  ");
        text.push_str(instruction);
    }
    text.push_str(" */");
    (text.into(), spans)
}

/// A line's address in the gutter: a native address as the listings write
/// it (`14000ca22`), an offset in a method body as D1 does (`0x0006`).
fn gutter_address(address: u64, native: bool) -> String {
    if native { fetch::address_label(address) } else { format!("0x{address:04x}") }
}

/// Which argument of a call the text at `at` is in (from 1), and the
/// called name: the commas before it inside the call's parentheses.
/// `None` outside a call.
fn call_argument(text: &str, at: usize) -> Option<(u32, String)> {
    let before = text.get(..at)?;
    let (mut depth, mut commas) = (0i32, 0u32);
    for (index, c) in before.char_indices().rev() {
        match c {
            ')' | ']' => depth += 1,
            '(' | '[' if depth > 0 => depth -= 1,
            '(' => {
                let called = before[..index].trim_end();
                let start =
                    called.char_indices().rev().find(|(_, c)| !(c.is_alphanumeric() || *c == '_')).map_or(0, |(at, c)| at + c.len_utf8());
                let word = &called[start..];
                let call = !word.is_empty() && !matches!(word, "if" | "while" | "for" | "switch" | "return" | "sizeof");
                return call.then(|| (commas + 1, word.to_owned()));
            }
            ',' if depth == 0 => commas += 1,
            _ => {}
        }
    }
    None
}

fn render_badge(badge: Badge, t: &Tokens) -> AnyElement {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .pl(px(6.))
        .pr(px(7.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(with_alpha(badge.color, 0x1f))
        .font_family(t.ui_font.clone())
        .children(badge.icon.map(|icon| Icon::new(icon).size(px(10.)).text_color(badge.color)))
        .child(div().text_size(px(11.)).text_color(badge.color).child(badge.text))
        .into_any_element()
}

impl Render for CodeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // A state shown instead of the C keeps the view's focus: Tab focuses
        // it before its lines come, and the focus of a view not drawn is lost.
        let holding_focus = |state: AnyElement| {
            div().size_full().key_context("BinaryDocument BinaryCode").track_focus(&self.focus_handle).child(state).into_any_element()
        };
        if let Some(state) = super::binary_state("binary-code-state", &self.session, &t, cx) {
            return holding_focus(state.into_any_element());
        }
        let name: SharedString = match &self.shows {
            Shows::Method(method) => self.method_name(method).unwrap_or_else(|| "this method".into()),
            Shows::Function(address) => self
                .decompilation
                .as_ref()
                .and_then(|decompilation| decompilation.annotated_name.clone().or_else(|| decompilation.name.clone()))
                .map_or_else(|| format!("sub_{address:x}").into(), SharedString::from),
        };
        if self.decompilation.is_none() {
            let state = match &self.progress {
                Progress::Failed(message) => fetch::failure(
                    "binary-code-failed",
                    format!("Couldn't decompile {name}").into(),
                    message.clone(),
                    cx.listener(|this, _, _, cx| this.retry(cx)),
                    &t,
                )
                .into_any_element(),
                Progress::Loading(preparing) => {
                    fetch::progress("binary-code-loading", format!("Decompiling {name}…").into(), preparing.clone(), &t).into_any_element()
                }
                Progress::Idle => super::empty_state(
                    "binary-code-state",
                    IconName::Binary,
                    "Nothing to decompile yet".into(),
                    "The engine isn't running for this binary.".into(),
                    &t,
                )
                .into_any_element(),
            };
            return holding_focus(state);
        }
        let font = font(t.mono_font.clone());
        let font_id = window.text_system().resolve_font(&font);
        if let Ok(advance) = window.text_system().advance(font_id, px(CODE_SIZE), 'm') {
            self.char_width = advance.width;
        }
        self.looks = self.decorations.resolve(self.lines());
        self.sync_rows(cx);
        let footer = match &self.progress {
            Progress::Failed(message) => Some(
                h_flex()
                    .id("binary-code-page-failed")
                    .flex_none()
                    .px(px(12.))
                    .py(px(6.))
                    .gap(px(10.))
                    .border_t_1()
                    .border_color(t.hairline)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(t.danger)
                            .child(format!("Lines after {} didn't load: {message}", self.lines().len())),
                    )
                    .child(
                        div()
                            .id("binary-code-retry")
                            .flex_none()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(t.link)
                            .child("Try again")
                            .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
                    )
                    .into_any_element(),
            ),
            Progress::Loading(_) => Some(
                h_flex()
                    .flex_none()
                    .px(px(12.))
                    .py(px(4.))
                    .gap(px(8.))
                    .child(crate::kit::spinner(11., t.text_muted))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("Loading more lines…"))
                    .into_any_element(),
            ),
            Progress::Idle => None,
        };
        // Cards under a line wrap with the width: a measured height is
        // only right at the width it was measured at.
        let width = self.viewport.get().size.width;
        if width != self.measured_width {
            self.measured_width = width;
            self.list.remeasure();
        }
        let viewport = self.viewport.clone();
        v_flex()
            .id("binary-code")
            // BinaryDocument here too: the document's keys (F8) must match as
            // deep as the focus, or a key bound everywhere (F8, Next problem)
            // wins at that depth.
            .key_context("BinaryDocument BinaryCode")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            // State 24's keys, bound in the Binary document's context.
            .on_action(cx.listener(|this, _: &Rename, window, cx| this.rename(window, cx)))
            .on_action(cx.listener(|this, _: &Comment, window, cx| this.comment(window, cx)))
            .on_action(cx.listener(|this, _: &SetType, window, cx| this.set_type(window, cx)))
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| this.references(window, cx)))
            .on_action(cx.listener(|this, _: &CopyAddress, _, cx| this.copy_address(cx)))
            .on_action(cx.listener(|this, _: &FollowCall, _, cx| this.follow(cx)))
            .on_action(cx.listener(|this, _: &StepInto, _, cx| this.step_into(cx)))
            .on_action(cx.listener(|this, _: &StepOver, _, cx| this.move_selection(true, cx)))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| this.scroll_sideways(event, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.focus_handle.focus(window, cx)))
            .size_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pt(px(4.))
                    .child(canvas(move |bounds, _, _| viewport.set(bounds), |_, _, _, _| {}).absolute().size_full())
                    .child(list(self.list.clone(), cx.processor(|this, index, window, cx| this.render_row(index, window, cx))).size_full()),
            )
            .children(footer)
            .children(self.menu.as_ref().map(|(menu, _)| menu_overlay(menu, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    #[test]
    fn unmodeled_lines_read_as_state_06_writes_them() {
        let mut decompilation = Decompilation::parse(&json!({
            "lines": [
                {"text": "    v5 = *(uint64_t*)(x1 + 0x10);", "source": {"address": "0x1a338", "bytes": "00"}},
                {"text": "    __opaque(\"AArch64 instruction semantics are not modeled\");", "source": {"address": "0x1a33c", "bytes": "00"}},
                {"text": "    __opaque(\"memory\");", "source": {"address": "0x1a344", "bytes": "00"}}
            ],
            "decompilation": {"unmodeled_instructions": [{"address": "0x1a33c", "text": "fmla v0.s, v1.s, v2.s"}]}
        }));
        decompilation.status = Status::Partial;
        let lines = unmodeled_lines(&decompilation);
        assert_eq!(lines.len(), 2, "every opaque line is amber");
        assert_eq!(lines[&1], [(0x1a33c, "fmla v0.s, v1.s, v2.s".to_owned())]);
        assert!(lines[&2].is_empty(), "an instruction the engine did not list keeps its own text");
        let (text, spans) = unmodeled_text(&decompilation.lines[1], &lines[&1]);
        assert_eq!(text.as_ref(), "    /* not modeled: 0x1a33c  fmla v0.s, v1.s, v2.s */");
        assert_eq!(&text[spans[0].range.clone()], "0x1a33c");
        assert_eq!(spans[0].class, Class::Number);
    }

    #[test]
    fn a_token_inside_a_call_is_that_calls_argument() {
        let text = "    HANDLE v2 = CreateFileW(rcx, 0x80000000, f(1, 2), 3);";
        let at = |piece: &str| text.find(piece).unwrap();
        assert_eq!(call_argument(text, at("rcx")), Some((1, "CreateFileW".to_owned())));
        assert_eq!(call_argument(text, at("0x80000000")), Some((2, "CreateFileW".to_owned())));
        assert_eq!(call_argument(text, at("2)")), Some((2, "f".to_owned())), "inside the inner call");
        assert_eq!(call_argument(text, at("3)")), Some((4, "CreateFileW".to_owned())));
        assert_eq!(call_argument(text, at("v2")), None, "outside the call");
        assert_eq!(call_argument("    if ((int32_t)v3 < 0x64) {", 17), None, "a cast is no call");
    }

    #[test]
    fn offsets_read_as_d1_writes_them() {
        assert_eq!(gutter_address(0x180001234, true), "180001234");
        assert_eq!(gutter_address(6, false), "0x0006");
        assert_eq!(gutter_address(0x1c, false), "0x001c");
        assert_eq!(gutter_address(0x12345, false), "0x12345");
    }

    #[test]
    fn a_write_is_saved_or_says_why_not() {
        assert_eq!(written(&json!({"status": "applied", "revision": 4})), Ok(()));
        assert_eq!(written(&json!({"status": "unchanged", "revision": 4})), Ok(()));
        assert!(written(&json!({"status": "rejected", "message": "no variable v9 in the pseudocode"})).is_err());
    }
}
