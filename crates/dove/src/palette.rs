//! The flight sheet: Ctrl+K's command palette, Ctrl+P's file finder and the
//! two symbol lists.
//!
//! A glass sheet that rises out of the flight bar with a fuzzy-filtered,
//! grouped result list and tabs for All, Files, Commands, Symbols (the
//! active file's, from its language server) and Project symbols (found by
//! the project's language servers as you type). Its text input
//! lives in the flight bar ([`Palette::input_element`]); the sheet itself is
//! this view, which the workspace places absolutely so its bottom edge sits
//! just above the bar. Choosing an entry closes the sheet, gives focus back
//! to the pane that had it, and then runs the entry, so pane-scoped actions
//! (save, close) reach the right pane; a symbol opens its file at its name.
//!
//! AI first: with a query, the All tab's first row asks Flock
//! (`Ask Flock: <query>`), which starts a session with the query as its
//! first prompt. Enter picks it unless a command label or a file matches.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, OutdentInline},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{self, CommandSpec, binding_chips},
    chrome::{agent_stack::flock_tile, flight_bar::{bounds_probe, key_chip, sheet_size}},
    fuzzy,
    lsp::{self, LspDocument, Symbol},
    motion::{self, Pace},
    panes::file_icon,
    theme::{Tokens, active_theme, tokens},
    workspace::Workspace,
};

/// Files listed in the All tab for a query.
const ALL_FILES: usize = 6;
/// Files listed in the Files tab.
const FINDER_FILES: usize = 80;
/// How far below its resting place the sheet starts rising from.
const RISE: Pixels = px(16.);
/// How far below its place a row starts when it staggers in.
const ROW_RISE: Pixels = px(4.);
/// Fade-in of one staggered row.
const ROW_FADE: Duration = Duration::from_millis(180);
/// The sheet's spring counts as settled within 1% of its target.
const SPRING_EPSILON: f32 = 0.01;
/// Rows rendered beyond the visible part of the list.
const LIST_OVERDRAW: Pixels = px(80.);
/// Space between neighbouring rows: the sheet's 2px gap in the design.
const ROW_GAP: f32 = 2.;
/// How much of a row's overflow its label absorbs relative to its detail:
/// next to nothing, so the detail truncates first.
const LABEL_SHRINK: f32 = 0.05;
/// Key context of the flight bar input while the sheet is open.
const KEY_CONTEXT: &str = "DoveFlight";
/// Symbols listed in a Symbols tab.
const LISTED_SYMBOLS: usize = 500;
/// Typing pauses this long before the language servers are asked for the
/// project's symbols.
const SYMBOL_DEBOUNCE: Duration = Duration::from_millis(120);

/// What the sheet lists; each is one tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    /// Commands, and the best matching files once there is a query.
    All,
    Files,
    Commands,
    /// The active file's symbols, from its language server.
    Symbols,
    /// The project's symbols matching the query, from its language servers.
    ProjectSymbols,
}

impl PaletteMode {
    const TABS: [PaletteMode; 5] = [
        PaletteMode::All,
        PaletteMode::Files,
        PaletteMode::Commands,
        PaletteMode::Symbols,
        PaletteMode::ProjectSymbols,
    ];

    fn index(self) -> usize {
        match self {
            PaletteMode::All => 0,
            PaletteMode::Files => 1,
            PaletteMode::Commands => 2,
            PaletteMode::Symbols => 3,
            PaletteMode::ProjectSymbols => 4,
        }
    }

    fn label(self) -> &'static str {
        match self {
            PaletteMode::All => "All",
            PaletteMode::Files => "Files",
            PaletteMode::Commands => "Commands",
            PaletteMode::Symbols => "Symbols",
            PaletteMode::ProjectSymbols => "Project symbols",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            PaletteMode::All => "Search commands and files…",
            PaletteMode::Files => "Search files by name…",
            PaletteMode::Commands => "Type a command…",
            PaletteMode::Symbols => "Go to a symbol in this file…",
            PaletteMode::ProjectSymbols => "Go to a symbol in the project…",
        }
    }

    /// Whether the tab lists a language server's symbols.
    fn lists_symbols(self) -> bool {
        matches!(self, PaletteMode::Symbols | PaletteMode::ProjectSymbols)
    }
}

/// Emitted once each time the sheet closes, whatever closed it (Esc, a click
/// outside, running an entry, or [`Palette::close`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteEvent {
    Dismissed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Closed,
    Open,
    /// Sinking back into the bar; drawn until its spring settles.
    Closing,
}

#[derive(Clone, Copy)]
enum Target {
    /// Index into `Palette::commands`; `flock` for the command that starts
    /// Flock, drawn on its logo.
    Command { ix: usize, icon: IconName, flock: bool },
    /// Index into `Palette::files`.
    File(usize),
    /// Index into `Palette::symbols`, with its kind's icon.
    Symbol { ix: usize, icon: IconName },
    /// Ask Flock the query.
    Ask,
}

struct Item {
    target: Target,
    /// Position among the selectable rows (none for a disabled one).
    slot: usize,
    label: SharedString,
    detail: Option<SharedString>,
    chips: Option<Rc<[SharedString]>>,
    /// A command that can't run now (it needs a project): listed muted
    /// with the reason as its detail, never selected.
    disabled: bool,
}

enum Row {
    Header(&'static str),
    Item(Item),
}

pub struct Palette {
    this: WeakEntity<Self>,
    workspace: WeakEntity<Workspace>,
    input: Entity<InputState>,
    mode: PaletteMode,
    phase: Phase,
    /// Bumped on every open from closed, so the sheet rises from the bar again.
    generation: u64,
    /// Bumped on open and on tab switches, so rows stagger in again.
    reveal: u64,
    revealed_at: Instant,
    commands: Vec<CommandSpec>,
    /// What each command is matched on: label and detail.
    command_keys: Vec<String>,
    /// Each command's key chips, from the keymap when the sheet opened.
    command_chips: Vec<Option<Rc<[SharedString]>>>,
    files: Arc<Vec<String>>,
    root: PathBuf,
    /// Whether the window has a project open: without one, the commands
    /// that need it are hidden, or listed disabled when the query names them.
    project: bool,
    /// The name of the agent the Ask row starts, when one can start.
    ask_agent: Option<SharedString>,
    /// The active file's language server, for the Symbols tab.
    symbol_doc: Option<Rc<LspDocument>>,
    /// What a Symbols tab lists: the file's symbols, or the project's for
    /// `symbols_query`.
    symbols: Vec<Symbol>,
    /// What each symbol is matched on: its name and what it is in.
    symbol_keys: Vec<String>,
    /// The query the project's `symbols` were asked with.
    symbols_query: String,
    /// What a Symbols tab says with nothing to list: asking, why not.
    symbols_note: Option<SharedString>,
    /// Asking the language servers.
    symbols_task: Task<()>,
    rows: Rc<Vec<Row>>,
    /// Row index of each selectable item.
    selectable: Vec<usize>,
    /// Index into `selectable`.
    selected: usize,
    count_label: SharedString,
    list: ListState,
    hovered_tab: Option<usize>,
    tabs_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    tab_bounds: [Rc<Cell<Option<Bounds<Pixels>>>>; 5],
    /// Where the input sits in the bar: clicks there do not dismiss the sheet.
    input_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    restore_focus: Option<FocusHandle>,
    close_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(PaletteMode::All.placeholder()));
        let subscriptions = vec![cx.subscribe_in(&input, window, Self::on_input_event)];
        Self {
            this: cx.weak_entity(),
            workspace,
            input,
            mode: PaletteMode::All,
            phase: Phase::Closed,
            generation: 0,
            reveal: 0,
            revealed_at: Instant::now(),
            commands: Vec::new(),
            command_keys: Vec::new(),
            command_chips: Vec::new(),
            files: Arc::default(),
            project: true,
            root: PathBuf::new(),
            ask_agent: None,
            symbol_doc: None,
            symbols: Vec::new(),
            symbol_keys: Vec::new(),
            symbols_query: String::new(),
            symbols_note: None,
            symbols_task: Task::ready(()),
            rows: Rc::default(),
            selectable: Vec::new(),
            selected: 0,
            count_label: SharedString::default(),
            list: ListState::new(0, ListAlignment::Top, LIST_OVERDRAW),
            hovered_tab: None,
            tabs_bounds: Rc::default(),
            tab_bounds: Default::default(),
            input_bounds: Rc::default(),
            restore_focus: None,
            close_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Open the sheet on `mode`'s tab with an empty query, or switch tabs and
    /// clear the query when it is already open. `nest` lists the nest
    /// overview command (it can be turned off in settings); `project`: the
    /// window has a project open; `ask_agent` names the agent the Ask row
    /// starts (`None`: Flock can't start, no row).
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &mut self,
        mode: PaletteMode,
        shell: &str,
        nest: bool,
        project: bool,
        ask_agent: Option<SharedString>,
        symbol_doc: Option<Rc<LspDocument>>,
        files: Arc<Vec<String>>,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commands = actions::commands(shell, active_theme(cx), nest, project);
        self.project = project;
        self.ask_agent = ask_agent;
        self.command_keys = self
            .commands
            .iter()
            .map(|command| match &command.detail {
                Some(detail) => format!("{} {}", command.label, detail),
                None => command.label.to_string(),
            })
            .collect();
        {
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            self.command_chips = self
                .commands
                .iter()
                .map(|command| {
                    let chips = binding_chips(&keymap, command.action.as_ref());
                    (!chips.is_empty()).then(|| Rc::from(chips))
                })
                .collect();
        }
        self.files = files;
        self.root = root;
        self.symbol_doc = symbol_doc;
        self.mode = mode;
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(mode.placeholder(), window, cx);
        });
        self.load_symbols(true, cx);
        self.rebuild("");
        self.restart_reveal();

        if self.phase != Phase::Open {
            if self.phase == Phase::Closed {
                self.generation = self.generation.wrapping_add(1);
            }
            self.phase = Phase::Open;
            self.close_task = None;
            self.restore_focus = window.focused(cx);
        }
        self.input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Whether the sheet is open (not closed and not sinking away).
    pub fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    /// Close the sheet and give focus back to where it was. Does nothing
    /// when it is not open. Emits [`PaletteEvent::Dismissed`].
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Open {
            return;
        }
        self.phase = Phase::Closing;
        self.hovered_tab = None;
        match self.restore_focus.take() {
            Some(focus) => focus.focus(window, cx),
            None => window.blur(cx),
        }

        let settle = if cx.reduce_motion() {
            Duration::ZERO
        } else {
            let start = SpringState {
                position: 1.,
                velocity: 0.,
            };
            motion::duration(motion::spring_pop().settle_time(start, 0., SPRING_EPSILON), cx)
        };
        self.close_task = Some(cx.spawn(async move |this, cx| {
            if !settle.is_zero() {
                cx.background_executor().timer(settle).await;
            }
            let _ = this.update(cx, |this, cx| {
                if this.phase == Phase::Closing {
                    this.phase = Phase::Closed;
                    this.close_task = None;
                    cx.notify();
                }
            });
        }));
        cx.emit(PaletteEvent::Dismissed);
        cx.notify();
    }

    /// The sheet's text input, for the flight bar to show while the sheet is
    /// open. It carries the sheet's keys: ↑/↓ move the selection, Tab and
    /// Shift+Tab switch tabs, Enter runs the selection and Esc closes.
    pub fn input_element(&self) -> AnyElement {
        let up = self.this.clone();
        let down = self.this.clone();
        let next_tab = self.this.clone();
        let previous_tab = self.this.clone();
        let escape = self.this.clone();
        div()
            .id("dove-flight-sheet-input")
            .key_context(KEY_CONTEXT)
            .relative()
            .flex_1()
            .min_w_0()
            .text_size(px(14.))
            // Capture, so the input's own up/down/tab handling never sees
            // these keys while the sheet is open.
            .capture_action(move |_: &MoveUp, _, cx| {
                if let Some(palette) = up.upgrade() {
                    cx.stop_propagation();
                    palette.update(cx, |palette, cx| palette.select_by(-1, cx));
                }
            })
            .capture_action(move |_: &MoveDown, _, cx| {
                if let Some(palette) = down.upgrade() {
                    cx.stop_propagation();
                    palette.update(cx, |palette, cx| palette.select_by(1, cx));
                }
            })
            .capture_action(move |_: &IndentInline, window, cx| {
                if let Some(palette) = next_tab.upgrade() {
                    cx.stop_propagation();
                    palette.update(cx, |palette, cx| palette.cycle_tab(1, window, cx));
                }
            })
            .capture_action(move |_: &OutdentInline, window, cx| {
                if let Some(palette) = previous_tab.upgrade() {
                    cx.stop_propagation();
                    palette.update(cx, |palette, cx| palette.cycle_tab(-1, window, cx));
                }
            })
            .on_action(move |_: &Escape, window, cx| {
                let _ = escape.update(cx, |palette, cx| palette.close(window, cx));
            })
            .child(Input::new(&self.input).appearance(false).text_size(px(14.)))
            .child(bounds_probe(self.input_bounds.clone()))
            .into_any_element()
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let query = self.input.read(cx).value();
                // The project's symbols are the servers' to find.
                if self.mode == PaletteMode::ProjectSymbols {
                    self.load_symbols(false, cx);
                }
                self.rebuild(&query);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.confirm(window, cx),
            _ => {}
        }
    }

    fn restart_reveal(&mut self) {
        self.reveal = self.reveal.wrapping_add(1);
        self.revealed_at = Instant::now();
    }

    fn set_mode(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Open {
            return;
        }
        if self.mode != mode {
            self.mode = mode;
            let query = self.input.read(cx).value();
            self.input
                .update(cx, |input, cx| input.set_placeholder(mode.placeholder(), window, cx));
            self.load_symbols(true, cx);
            self.rebuild(&query);
            self.restart_reveal();
        }
        self.input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = PaletteMode::TABS.len() as isize;
        let next = (self.mode.index() as isize + delta).rem_euclid(count) as usize;
        self.set_mode(PaletteMode::TABS[next], window, cx);
    }

    /// Ask for what the shown Symbols tab lists: the file's symbols once,
    /// the project's for the query (after a pause in typing). On another
    /// tab, forget them. `entered`: the tab was just shown, so what is
    /// listed is another tab's.
    fn load_symbols(&mut self, entered: bool, cx: &mut Context<Self>) {
        match self.mode {
            PaletteMode::Symbols => {
                self.set_symbols(Vec::new(), String::new());
                let Some(doc) = self.symbol_doc.clone() else {
                    self.symbols_note = Some("Open a file with a language server to list its symbols".into());
                    self.symbols_task = Task::ready(());
                    return;
                };
                if !doc.has_symbols(cx) {
                    let server = doc.server_name(cx).unwrap_or("The language server");
                    let why = if doc.status_label(cx).is_some() { "doesn't list this file's symbols" } else { "isn't running" };
                    self.symbols_note = Some(format!("{server} {why}").into());
                    self.symbols_task = Task::ready(());
                    return;
                }
                self.symbols_note = Some("Asking the language server…".into());
                let symbols = doc.symbols(cx);
                self.symbols_task = cx.spawn(async move |this, cx| {
                    let symbols = symbols.await;
                    let _ = this.update(cx, |this, cx| this.symbols_loaded(symbols, String::new(), cx));
                });
            }
            PaletteMode::ProjectSymbols => {
                let query = self.input.read(cx).value().trim().to_owned();
                if entered {
                    self.set_symbols(Vec::new(), String::new());
                    self.symbols_note = Some("Asking the language servers…".into());
                }
                self.symbols_task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SYMBOL_DEBOUNCE).await;
                    let Ok(request) = this.update(cx, |this, cx| lsp::project_symbols(&this.root, &query, cx)) else {
                        return;
                    };
                    let symbols = match request {
                        Some(request) => request.await,
                        None => Err(anyhow::anyhow!(
                            "No running language server finds symbols by name: open one of the project's files first"
                        )),
                    };
                    let _ = this.update(cx, |this, cx| this.symbols_loaded(symbols, query, cx));
                });
            }
            PaletteMode::All | PaletteMode::Files | PaletteMode::Commands => {
                self.set_symbols(Vec::new(), String::new());
                self.symbols_note = None;
                self.symbols_task = Task::ready(());
            }
        }
    }

    fn set_symbols(&mut self, symbols: Vec<Symbol>, query: String) {
        self.symbol_keys = symbols
            .iter()
            .map(|symbol| match &symbol.container {
                Some(container) => format!("{} {container}", symbol.name),
                None => symbol.name.clone(),
            })
            .collect();
        self.symbols = symbols;
        self.symbols_query = query;
    }

    /// The language servers answered for `query`.
    fn symbols_loaded(&mut self, symbols: anyhow::Result<Vec<Symbol>>, query: String, cx: &mut Context<Self>) {
        self.symbols_note = match &symbols {
            Err(err) => Some(lsp::error_text(err).into()),
            Ok(symbols) if !symbols.is_empty() => None,
            Ok(_) if self.mode == PaletteMode::Symbols => Some("No symbols in this file".into()),
            Ok(_) if query.is_empty() => Some("Type a name to find it in the project".into()),
            Ok(_) => Some("No matches".into()),
        };
        self.set_symbols(symbols.unwrap_or_default(), query);
        let query = self.input.read(cx).value();
        self.rebuild(&query);
        cx.notify();
    }

    /// The rows of a Symbols tab: the symbols matching `query`, best first
    /// (an empty query keeps the servers' order).
    fn rebuild_symbols(&mut self, query: &str) {
        let candidates = self.symbols.iter().zip(&self.symbol_keys).map(|(symbol, key)| (symbol.name.as_str(), key.as_str()));
        let mut listed: Vec<usize> =
            fuzzy::rank_labeled(query, candidates, LISTED_SYMBOLS).into_iter().map(|hit| hit.ix).collect();
        // What the servers found for this very query and dove's matching
        // would not have: theirs to judge.
        if self.mode == PaletteMode::ProjectSymbols && query == self.symbols_query {
            let mut found = vec![false; self.symbols.len()];
            listed.iter().for_each(|ix| found[*ix] = true);
            listed.extend((0..self.symbols.len()).filter(|ix| !found[*ix]).take(LISTED_SYMBOLS - listed.len()));
        }
        let mut rows = Vec::with_capacity(listed.len() + 1);
        if !listed.is_empty() {
            rows.push(Row::Header(if self.mode == PaletteMode::Symbols { "In this file" } else { "In the project" }));
        }
        let mut selectable = Vec::with_capacity(listed.len());
        for ix in listed {
            let symbol = &self.symbols[ix];
            selectable.push(rows.len());
            rows.push(Row::Item(Item {
                target: Target::Symbol { ix, icon: symbol_icon(symbol) },
                slot: selectable.len() - 1,
                label: SharedString::from(symbol.name.clone()),
                detail: Some(symbol_detail(symbol, &self.root, self.mode == PaletteMode::ProjectSymbols).into()),
                chips: None,
                disabled: false,
            }));
        }
        self.count_label = match selectable.len() {
            1 => SharedString::new_static("1 result"),
            n => SharedString::from(format!("{n} results")),
        };
        self.list.reset(rows.len());
        self.rows = Rc::new(rows);
        self.selectable = selectable;
        self.selected = 0;
    }

    fn rebuild(&mut self, query: &str) {
        let query = query.trim();
        if self.mode.lists_symbols() {
            self.rebuild_symbols(query);
            return;
        }
        let mut rows = Vec::new();
        let mut selectable = Vec::new();
        let mut push_item = |rows: &mut Vec<Row>, mut item: Item| {
            if !item.disabled {
                item.slot = selectable.len();
                selectable.push(rows.len());
            }
            rows.push(Row::Item(item));
        };

        // The AI-first row leads the All tab whenever there is a query.
        let ask = self
            .ask_agent
            .as_ref()
            .filter(|_| self.mode == PaletteMode::All && !query.is_empty());
        if let Some(agent) = ask {
            push_item(
                &mut rows,
                Item {
                    target: Target::Ask,
                    slot: 0,
                    label: SharedString::from(format!("Ask {agent}: {query}")),
                    detail: None,
                    chips: None,
                    disabled: false,
                },
            );
        }
        // Whether a command label or a file matched, so Enter picks that
        // rather than the Ask row.
        let better_match;

        let files = if self.mode == PaletteMode::Files || (self.mode == PaletteMode::All && !query.is_empty()) {
            let limit = if self.mode == PaletteMode::Files {
                FINDER_FILES
            } else {
                ALL_FILES
            };
            fuzzy::rank_scored(query, self.files.iter().map(String::as_str), true, limit)
        } else {
            Vec::new()
        };
        let push_files = |rows: &mut Vec<Row>, push_item: &mut dyn FnMut(&mut Vec<Row>, Item)| {
            if files.is_empty() {
                return;
            }
            rows.push(Row::Header("Files"));
            for file in &files {
                let ix = file.ix;
                let relative = self.files[ix].as_str();
                let (label, detail) = match relative.rsplit_once('/') {
                    Some((dir, name)) => (
                        SharedString::from(name.to_string()),
                        Some(SharedString::from(dir.to_string())),
                    ),
                    None => (SharedString::from(relative.to_string()), None),
                };
                push_item(
                    rows,
                    Item {
                        target: Target::File(ix),
                        slot: 0,
                        label,
                        detail,
                        chips: None,
                        disabled: false,
                    },
                );
            }
        };

        if self.mode == PaletteMode::Files {
            better_match = !files.is_empty();
            push_files(&mut rows, &mut push_item);
        } else {
            let ranked = listed_commands(&self.commands, &self.command_keys, query);
            // Groups come in the order of their best entry and entries in
            // rank order, so the first row is the best match (an empty query
            // keeps the declared order). In All the files follow the first
            // group, or lead when the best file beats the best command.
            let mut groups: Vec<actions::CommandGroup> = Vec::new();
            for hit in &ranked {
                let group = self.commands[hit.ix].group;
                if !groups.contains(&group) {
                    groups.push(group);
                }
            }
            let files_first = files
                .first()
                .is_some_and(|file| ranked.first().is_none_or(|command| file.score > command.score));
            better_match = !files.is_empty()
                || ranked
                    .iter()
                    .find(|hit| self.commands[hit.ix].unavailable.is_none())
                    .is_some_and(|hit| hit.score > 0);
            let mut files_placed = self.mode != PaletteMode::All;
            if !files_placed && files_first {
                push_files(&mut rows, &mut push_item);
                files_placed = true;
            }
            for group in groups {
                rows.push(Row::Header(group.label()));
                for hit in &ranked {
                    let ix = hit.ix;
                    let command = &self.commands[ix];
                    if command.group != group {
                        continue;
                    }
                    let disabled = command.unavailable.is_some();
                    push_item(
                        &mut rows,
                        Item {
                            target: Target::Command {
                                ix,
                                icon: command.icon,
                                flock: command.action.partial_eq(&actions::NewAgent),
                            },
                            slot: usize::MAX,
                            label: command.label.clone(),
                            detail: command.unavailable.clone().or_else(|| command.detail.clone()),
                            chips: if disabled { None } else { self.command_chips.get(ix).cloned().flatten() },
                            disabled,
                        },
                    );
                }
                if !files_placed {
                    push_files(&mut rows, &mut push_item);
                    files_placed = true;
                }
            }
            if !files_placed {
                push_files(&mut rows, &mut push_item);
            }
        }

        let matched = selectable.len();
        self.count_label = match matched {
            1 => SharedString::new_static("1 result"),
            n => SharedString::from(format!("{n} results")),
        };
        self.list.reset(rows.len());
        self.rows = Rc::new(rows);
        self.selectable = selectable;
        // Start on the best match; the Ask row when nothing better matched.
        self.selected = usize::from(ask.is_some() && better_match);
    }

    fn select_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.phase != Phase::Open || self.selectable.is_empty() {
            return;
        }
        let count = self.selectable.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(count) as usize;
        let row = self.selectable[self.selected];
        if self.selected == 0 {
            self.list.scroll_to_reveal_item(0);
        } else {
            self.list.scroll_to_reveal_item(row);
            // Moving up into a group shows its header too.
            if delta < 0 && matches!(self.rows.get(row - 1), Some(Row::Header(_))) {
                self.list.scroll_to_reveal_item(row - 1);
            }
        }
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Open {
            return;
        }
        let Some(Row::Item(item)) = self
            .selectable
            .get(self.selected)
            .and_then(|row| self.rows.get(*row))
        else {
            return;
        };
        enum Run {
            Action(Box<dyn Action>),
            Open(PathBuf),
            Symbol(Symbol),
            Ask(String),
        }
        let run = match item.target {
            Target::Command { ix, .. } => Run::Action(self.commands[ix].action.boxed_clone()),
            Target::File(ix) => Run::Open(
                self.root
                    .join(self.files[ix].replace('/', std::path::MAIN_SEPARATOR_STR)),
            ),
            Target::Symbol { ix, .. } => Run::Symbol(self.symbols[ix].clone()),
            Target::Ask => Run::Ask(self.input.read(cx).value().trim().to_string()),
        };
        // Closing gives focus back to the pane first, so the entry, run after
        // this update, reaches the pane it is scoped to.
        self.close(window, cx);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| match run {
            Run::Action(action) => window.dispatch_action(action, cx),
            Run::Open(path) => {
                let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
            }
            Run::Symbol(symbol) => {
                let (line, col) = symbol.place();
                let _ = workspace.update(cx, |workspace, cx| {
                    workspace.open_file_at(symbol.path, line, col, window, cx)
                });
            }
            Run::Ask(prompt) => {
                let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
            }
        });
    }

    fn render_tabs(&self, open: bool, t: &Rc<Tokens>, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.mode.index();
        let slider = self
            .tabs_bounds
            .get()
            .zip(self.tab_bounds[active].get())
            .map(|(row, tab)| {
                div()
                    .absolute()
                    .top(tab.origin.y - row.origin.y)
                    .h(tab.size.height)
                    .rounded(px(9.))
                    .bg(t.panel_bg)
                    // Design: `0 1 3` at 8%; the theme's shadow ink is 20%.
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(1.), t.shadow.opacity(0.4)).blur_radius(px(3.)),
                    ])
                    .with_spring(
                        "dove-flight-tab-x",
                        SpringAnimation::new(motion::spring_move()).to(tab.origin.x - row.origin.x),
                        |slider, x| slider.left(x),
                    )
                    .with_spring(
                        "dove-flight-tab-w",
                        SpringAnimation::new(motion::spring_move()).to(tab.size.width),
                        |slider, width| slider.map_element(|slider| slider.w(width)),
                    )
            });

        let hover_bg = t.hover_bg;
        h_flex()
            .relative()
            .flex_none()
            .w_full()
            .h(px(36.))
            .px(px(4.))
            .gap(px(4.))
            .children(slider)
            .children(PaletteMode::TABS.into_iter().enumerate().map(|(ix, mode)| {
                let is_active = ix == active;
                let hovered = !is_active && self.hovered_tab == Some(ix);
                div()
                    .id(("dove-flight-tab", ix))
                    .relative()
                    .flex_none()
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(9.))
                    .text_size(px(13.))
                    .font_weight(if is_active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if is_active { t.text } else { t.text_secondary })
                    .child(mode.label())
                    .child(bounds_probe(self.tab_bounds[ix].clone()))
                    .when(open, |tab| {
                        tab.cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_mode(mode, window, cx)
                            }))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                let next = if *hovered {
                                    Some(ix)
                                } else if this.hovered_tab == Some(ix) {
                                    None
                                } else {
                                    this.hovered_tab
                                };
                                if next != this.hovered_tab {
                                    this.hovered_tab = next;
                                    cx.notify();
                                }
                            }))
                    })
                    .with_spring(
                        ("dove-flight-tab-hover", ix),
                        SpringAnimation::new(motion::spring_move()).to(if hovered { 1f32 } else { 0f32 }),
                        move |tab, amount| tab.bg(hover_bg.opacity(amount.clamp(0., 1.))),
                    )
            }))
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(self.count_label.clone()),
            )
            .child(bounds_probe(self.tabs_bounds.clone()))
    }

    fn render_results(&self, open: bool, t: &Rc<Tokens>, cx: &App) -> AnyElement {
        if self.rows.is_empty() {
            let empty: SharedString = if !self.project && self.mode == PaletteMode::Files {
                "No project open: open a folder to find its files".into()
            } else if self.mode.lists_symbols() {
                self.symbols_note.clone().unwrap_or_else(|| "No matches".into())
            } else {
                "No matches".into()
            };
            return div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .text_color(t.text_muted)
                .child(empty)
                .into_any_element();
        }

        let fade = motion::duration(ROW_FADE, cx);
        let window_len = motion::stagger(usize::MAX, cx) + fade;
        let row_ctx = RowContext {
            t: t.clone(),
            rows: self.rows.clone(),
            files: self.files.clone(),
            this: self.this.clone(),
            selected_row: self.selectable.get(self.selected).copied(),
            open,
            stagger: (self.revealed_at.elapsed() < window_len).then_some(self.reveal),
            fade,
        };
        list(self.list.clone(), move |ix, _, cx| row_ctx.render(ix, cx))
            .flex_1()
            .w_full()
            .into_any_element()
    }

    fn render_footer(&self, t: &Tokens) -> impl IntoElement {
        let hint = |label: &'static str| div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(label);
        let key_icon = |name: IconName| key_chip(Icon::new(name).size(px(11.)).text_color(t.text_secondary), t);
        h_flex()
            .flex_none()
            .w_full()
            .h(px(30.))
            .px(px(10.))
            .gap(px(8.))
            .child(key_icon(IconName::ArrowUp))
            .child(key_icon(IconName::ArrowDown))
            .child(hint("move"))
            .child(div().flex_none().w(px(6.)))
            .child(key_icon(IconName::CornerDownLeft))
            .child(hint("open"))
            .child(div().flex_none().w(px(6.)))
            .child(key_chip("Tab", t))
            .child(hint("switch"))
            .child(div().flex_1())
            .child(key_chip("Esc", t))
            .child(hint("close"))
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.phase == Phase::Closed {
            return Empty.into_any_element();
        }
        let t = tokens(cx);
        let open = self.phase == Phase::Open;
        let playback = if motion::pace(cx) == Pace::Fast {
            SpringPlayback::Completed
        } else {
            SpringPlayback::Running
        };

        let size = sheet_size(window.viewport_size(), &t);
        let sheet = v_flex()
            .id("dove-flight-sheet")
            .relative()
            .w(size.width)
            .h(size.height)
            .pt(px(10.))
            .px(px(10.))
            .pb(px(8.))
            .gap(px(2.))
            .rounded(t.radius_sheet)
            // Fades with the rise spring's opacity, and is not painted at all
            // once the sheet has closed.
            .backdrop_blur(t.glass_blur)
            .bg(t.glass_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![
                BoxShadow::new(px(0.), px(20.), t.shadow).blur_radius(px(50.)),
            ])
            .font_family(t.ui_font.clone())
            .child(self.render_tabs(open, &t, cx))
            .child(self.render_results(open, &t, cx))
            .child(self.render_footer(&t))
            .when(open, |sheet| {
                sheet
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        let in_input = this
                            .input_bounds
                            .get()
                            .is_some_and(|bounds| bounds.contains(&event.position));
                        if !in_input {
                            this.close(window, cx);
                        }
                    }))
            });

        // Rises out of the bar on open and sinks back into it on close; the
        // same spring is retargeted, so an interrupted open reverses smoothly.
        div()
            .child(sheet.with_spring(
                ("dove-flight-sheet-rise", self.generation),
                SpringAnimation::new(motion::spring_pop())
                    .to(if open { 1f32 } else { 0f32 })
                    .from(0f32)
                    .with_epsilon(SPRING_EPSILON)
                    .playback(playback),
                |sheet, shown| sheet.top(RISE * (1. - shown)).opacity(shown.clamp(0., 1.)),
            ))
            .into_any_element()
    }
}

/// What the list's row renderer needs; cheap handles only.
struct RowContext {
    t: Rc<Tokens>,
    rows: Rc<Vec<Row>>,
    files: Arc<Vec<String>>,
    this: WeakEntity<Palette>,
    selected_row: Option<usize>,
    open: bool,
    /// The reveal generation while rows are still staggering in.
    stagger: Option<u64>,
    fade: Duration,
}

impl RowContext {
    fn render(&self, ix: usize, cx: &mut App) -> AnyElement {
        let t = &self.t;
        let row = match &self.rows[ix] {
            // The sheet's 2px gap between its children (the design lays rows
            // out as siblings of the tabs) is the bottom of each row here.
            Row::Header(label) => div()
                .w_full()
                .h(px(28. + ROW_GAP))
                .pt(px(10.))
                .px(px(12.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_muted)
                .child(*label)
                .into_any_element(),
            Row::Item(item) => self.render_item(ix, item),
        };

        let Some(reveal) = self.stagger else {
            return row;
        };
        let delay = motion::stagger(ix, cx);
        let total = delay + self.fade;
        div()
            .relative()
            .w_full()
            .child(row)
            .with_animation(
                ("dove-flight-row-in", (reveal << 16) ^ ix as u64),
                Animation::new(total).with_easing(ease_out_quint()),
                move |row, progress| {
                    let shown = motion::delayed(progress, delay, total);
                    row.opacity(shown).top(ROW_RISE * (1. - shown))
                },
            )
            .into_any_element()
    }

    fn render_item(&self, ix: usize, item: &Item) -> AnyElement {
        let t = &self.t;
        let selected = self.selected_row == Some(ix);
        let slot = item.slot;
        let tile = div()
            .flex_none()
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.));
        let tile = match item.target {
            // Flock's rows (Ask, New agent) are its logo.
            Target::Command { flock: true, .. } | Target::Ask => flock_tile(px(28.), px(8.), t).shadow(vec![
                BoxShadow::new(px(0.), px(1.), t.shadow.opacity(0.67)).blur_radius(px(2.)),
            ]),
            // Blocks sit on a filled tile in their block's colour, like their
            // app icon; everything else on the neutral tile files use.
            Target::Command { icon, .. } => match app_tile(icon, t) {
                Some(fill) => tile
                    .bg(fill)
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(1.), t.shadow.opacity(0.67)).blur_radius(px(2.)),
                    ])
                    .child(Icon::new(icon).size(px(16.)).text_color(on_app_tile(t))),
                None => tile
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.border_strong)
                    .child(Icon::new(icon).size(px(16.)).text_color(t.text_secondary)),
            },
            Target::Symbol { icon, .. } => tile
                .bg(t.panel_bg)
                .border_1()
                .border_color(t.border_strong)
                .child(Icon::new(icon).size(px(16.)).text_color(t.text_secondary)),
            Target::File(file) => tile.bg(t.panel_bg).border_1().border_color(t.border_strong).child(
                file_icon(Path::new(&self.files[file]), t.text_secondary, t).size(px(15.)),
            ),
        };
        // A command that needs a project, with none open: there, muted.
        let disabled = item.disabled;
        let tile = if disabled { tile.opacity(0.45) } else { tile };

        let tint = t.accent_tint;
        let row = h_flex()
            .id(("dove-flight-row", ix))
            .w_full()
            .h(px(40.))
            .px(px(10.))
            .gap(px(12.))
            .rounded(px(10.))
            .child(tile)
            // Label and detail take the row's free width, so the key chips
            // sit at its right padding; a long detail truncates first, then
            // the label.
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(12.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink(LABEL_SHRINK)
                            .truncate()
                            .text_size(px(14.))
                            .text_color(if disabled { t.text_muted } else { t.text })
                            .when(selected, |label| label.font_weight(FontWeight::MEDIUM))
                            .child(item.label.clone()),
                    )
                    .when_some(item.detail.clone(), |row, detail| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .child(detail),
                        )
                    }),
            )
            .when_some(item.chips.as_ref(), |row, chips| {
                row.children(chips.iter().map(|chip| key_chip(chip.clone(), t)))
            })
            .when(self.open && !disabled, |row| {
                let hover = self.this.clone();
                let click = self.this.clone();
                row.cursor_pointer()
                    .on_mouse_move(move |_, _, cx| {
                        let _ = hover.update(cx, |palette, cx| {
                            if palette.selected != slot {
                                palette.selected = slot;
                                cx.notify();
                            }
                        });
                    })
                    .on_click(move |_, window, cx| {
                        let _ = click.update(cx, |palette, cx| {
                            palette.selected = slot;
                            palette.confirm(window, cx);
                        });
                    })
            })
            .with_spring(
                ("dove-flight-row-selected", ix),
                SpringAnimation::new(motion::spring_move()).to(if selected { 1f32 } else { 0f32 }),
                move |row, amount| row.bg(tint.opacity(amount.clamp(0., 1.))),
            );
        div().w_full().pb(px(ROW_GAP)).child(row).into_any_element()
    }
}

/// The icon of a symbol's kind.
fn symbol_icon(symbol: &Symbol) -> IconName {
    use dove_lsp::lsp_types::SymbolKind as Kind;
    match symbol.kind {
        Kind::FUNCTION | Kind::METHOD | Kind::CONSTRUCTOR | Kind::OPERATOR => IconName::SquareFunction,
        Kind::STRUCT | Kind::CLASS | Kind::OBJECT => IconName::Box,
        Kind::INTERFACE => IconName::Shapes,
        Kind::ENUM | Kind::ENUM_MEMBER => IconName::List,
        Kind::MODULE | Kind::NAMESPACE | Kind::PACKAGE | Kind::FILE => IconName::Package,
        Kind::VARIABLE | Kind::FIELD | Kind::PROPERTY | Kind::KEY => IconName::Variable,
        Kind::CONSTANT | Kind::NUMBER | Kind::STRING | Kind::BOOLEAN => IconName::Hash,
        Kind::TYPE_PARAMETER => IconName::Type,
        _ => IconName::Braces,
    }
}

/// What a symbol's row says after its name: its kind, what it is in and
/// where it is (its line, with its file for a project symbol).
fn symbol_detail(symbol: &Symbol, root: &Path, with_file: bool) -> String {
    let place = if with_file {
        let file = symbol
            .path
            .strip_prefix(root)
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| symbol.path.to_string_lossy().into_owned());
        format!("{file}:{}", symbol.line())
    } else {
        format!("line {}", symbol.line())
    };
    match &symbol.container {
        Some(container) => format!("{} in {container} · {place}", symbol.kind_label()),
        None => format!("{} · {place}", symbol.kind_label()),
    }
}

/// The commands listed for `query` (`keys`: what each is matched on), best
/// first. One that can't run now (it needs a project and none is open) is
/// listed only once the query names it, after those that can: the palette
/// of the empty window shows what works there.
fn listed_commands(commands: &[CommandSpec], keys: &[String], query: &str) -> Vec<fuzzy::Hit> {
    let mut ranked = fuzzy::rank_labeled(
        query,
        commands
            .iter()
            .zip(keys)
            .map(|(command, key)| (command.label.as_str(), key.as_str())),
        usize::MAX,
    );
    if query.is_empty() {
        ranked.retain(|hit| commands[hit.ix].unavailable.is_none());
    } else {
        // Stable: rank order within each.
        ranked.sort_by_key(|hit| commands[hit.ix].unavailable.is_some());
    }
    ranked
}

/// The fill of a block command's tile, by its icon: dark for terminals,
/// the markdown blue for the preview. `None` for commands that are not
/// blocks (they get the neutral tile).
fn app_tile(icon: IconName, t: &Tokens) -> Option<Hsla> {
    match icon {
        IconName::SquareTerminal | IconName::Columns2 | IconName::Rows2 => Some(t.terminal_ansi[0]),
        IconName::BookOpen => Some(t.filetype.markdown),
        _ => None,
    }
}

/// The glyph colour on a filled tile: the light ink of the theme.
fn on_app_tile(t: &Tokens) -> Hsla {
    if t.dark { t.text } else { t.on_primary }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    use crate::theme::ThemeId;

    fn keys(commands: &[CommandSpec]) -> Vec<String> {
        commands
            .iter()
            .map(|command| match &command.detail {
                Some(detail) => format!("{} {}", command.label, detail),
                None => command.label.to_string(),
            })
            .collect()
    }

    fn is<A: Action>(command: &CommandSpec) -> bool {
        command.action.as_any().is::<A>()
    }

    #[test]
    fn without_a_project_the_palette_lists_what_works_there() {
        let commands = actions::commands("in ~", ThemeId::Dusk, true, false);
        let keys = keys(&commands);
        let listed: Vec<&CommandSpec> = listed_commands(&commands, &keys, "").iter().map(|hit| &commands[hit.ix]).collect();
        assert!(listed.iter().all(|command| command.unavailable.is_none()));
        assert!(listed.iter().any(|command| is::<actions::OpenFolder>(command)));
        assert!(listed.iter().any(|command| is::<crate::projects::ProjectSwitcher>(command)));
        assert!(listed.iter().any(|command| is::<crate::projects::NewWindow>(command)));
        assert!(listed.iter().any(|command| is::<actions::OpenSettings>(command)));
        assert!(listed.iter().any(|command| is::<actions::OpenGuardsSettings>(command)));
        for hidden in [
            listed.iter().any(|command| is::<actions::NewAgent>(command)),
            listed.iter().any(|command| is::<actions::NewTerminal>(command)),
            listed.iter().any(|command| is::<actions::BuildProject>(command)),
            listed.iter().any(|command| is::<actions::OpenGitGraph>(command)),
            listed.iter().any(|command| is::<crate::projects::CloseProject>(command)),
            listed.iter().any(|command| is::<crate::panes::debug::StartDebugging>(command)),
        ] {
            assert!(!hidden, "a project's command is listed with no project open");
        }
    }

    #[test]
    fn a_project_command_asked_for_without_a_project_is_disabled_with_why() {
        let commands = actions::commands("in ~", ThemeId::Dusk, true, false);
        let keys = keys(&commands);
        let listed = listed_commands(&commands, &keys, "new");
        let agent = listed.iter().position(|hit| is::<actions::NewAgent>(&commands[hit.ix])).expect("New agent listed");
        assert_eq!(commands[listed[agent].ix].unavailable.as_deref(), Some(actions::NEEDS_PROJECT));
        // What works comes first.
        let window = listed.iter().position(|hit| is::<crate::projects::NewWindow>(&commands[hit.ix])).expect("New window listed");
        assert!(window < agent);
        assert!(commands[listed[window].ix].unavailable.is_none());
    }

    #[test]
    fn with_a_project_every_command_runs() {
        let commands = actions::commands("pwsh in ~/code/kestrel", ThemeId::Dusk, true, true);
        assert!(commands.iter().all(|command| command.unavailable.is_none()));
        let keys = keys(&commands);
        assert_eq!(listed_commands(&commands, &keys, "").len(), commands.len());
    }
}
