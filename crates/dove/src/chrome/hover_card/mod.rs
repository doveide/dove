//! The editor's hover card: one glass card for everything under the
//! pointer, drawn by dove instead of the editor's own hover and diagnostic
//! popovers (`EditorState::set_host_hover_cards`).
//!
//! Top to bottom ("Hover on a symbol", "Hover on a problem"): the problem
//! under the pointer (its message, the agent who wrote the line and what
//! it is doing, then Fix now / Quick fix / Ask the agent), then the symbol
//! (its container and signature in mono, the documentation, who added the
//! line when an agent did) and its actions (Go to definition, References
//! with their count, Explain). Over an `#include`, `use` or `import` path
//! the symbol part shows the file and what it provides; while the debugger
//! is paused, a variable's value in the selected frame.
//!
//! The editor decides what is under the pointer (after its hover delay) and
//! drops it when the pointer leaves. The card opens only while nothing else
//! is open (a menu, the references list, a completion list, a sheet), stays
//! while the pointer moves from the symbol into the card, and closes when
//! the pointer moves on, on a press outside it and on any key: the rules
//! are in [`gate`].

mod gate;
mod parse;

use std::{
    cell::Cell,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use dove_dap::protocol::Variable;
use dove_lsp::lsp_types as lsp;
use gpui_kit::assets::IconName;
use gpui_kit::base::input::{DiagnosticEntry, DiagnosticSeverity};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Rope, h_flex,
    highlighter::{HighlightTheme, SyntaxHighlighter},
    input::{EditorState, GoToDefinition, HoverPopoverState, RopeExt as _},
    text::TextView,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use parse::{DocBlock, HoverInfo, NameRole, parse_hover, split_value};

use crate::{
    chrome::{floating, quick_fix},
    kit::{Role, role_icon},
    lsp::LspDocument,
    motion,
    panes::{
        agent::code_context::{self, Part},
        debug::{
            self as debugger,
            rust_values,
            store::DebugStore,
        },
    },
    theme::{Tokens, tokens, with_alpha},
    workspace::Workspace,
};

/// The symbol card's width ("Hover on a symbol"), kept inside the window.
const WIDTH: f32 = 440.;
/// The problem card's ("Hover on a problem").
const PROBLEM_WIDTH: f32 = 460.;
/// Distance kept from the window's edges.
const EDGE: f32 = 8.;
/// Gap between the symbol's line and the card (12972, 13675).
const GAP: f32 = 2.;
/// How far left of the hovered text the card starts: 20px for a symbol
/// (12972), 22.5px for a problem (13675).
const INSET: f32 = 20.;
const PROBLEM_INSET: f32 = 22.5;
const RADIUS: f32 = 10.;
/// The documentation scrolls past this height.
const DOC_MAX_HEIGHT: f32 = 180.;
/// Signature lines shown before "…".
const MAX_CODE_LINES: usize = 14;
/// Quick fixes shown as pills.
const MAX_FIXES: usize = 2;
/// Above the editor's own popups (completion, code actions).
const PRIORITY: usize = 100;
const FADE_IN: Duration = Duration::from_millis(140);
/// How far the card rises while it fades in.
const RISE: f32 = 4.;
/// The paused debugger's value card ("Run tab · debugger", Hover a value in
/// the code): 300 wide, 18px left of the word, its bottom 29px above the
/// word's 18px highlight.
const VALUE_WIDTH: f32 = 300.;
const VALUE_INSET: f32 = 18.;
const VALUE_GAP: f32 = 29.;
const WORD_HEIGHT: f32 = 18.;
/// A symbol card's word chip (12972: #ffffff14, 1px wider than the word on
/// each side), drawn when the editor leaves the word to the card.
const CHIP_OUTSET: f32 = 1.;
/// A struct's fields shown in the value card.
const VALUE_CHILDREN: usize = 8;

/// What a file pane hands the card.
pub struct HoverCardRequest {
    pub editor: Entity<EditorState>,
    /// The path as the agent should read it (relative to the project).
    pub place: String,
    /// The editor's language ("cpp"), for highlighting and fences.
    pub language: &'static str,
    pub doc: Option<Rc<LspDocument>>,
    pub workspace: WeakEntity<Workspace>,
}

pub enum HoverCardEvent {
    /// References was clicked for the symbol at this byte offset.
    FindReferences(usize),
    /// A card on text no editor draws ([`HoverCard::placed`]) closed
    /// itself: the pointer left it, a press landed outside it, or one of
    /// its actions ran.
    Dismissed,
    /// Go to definition was clicked on such a card before the definition
    /// was known: the host goes, from this byte offset.
    GoToDefinition(usize),
    /// Fix with AI on a problem: the editor changes 0-based `lines` as
    /// `instruction` says, in place.
    FixWithAi { lines: std::ops::Range<usize>, instruction: String },
    /// Explain on a problem: the answer under 0-based `lines`.
    Explain { lines: std::ops::Range<usize>, question: String },
}

/// An agent's change the hovered line is in, as the file pane knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentNote {
    pub role: Role,
    /// The runtime's name for the agent, to ask it.
    pub agent: SharedString,
    /// When it changed the line: "4 min ago", "now".
    pub ago: String,
    /// What it is doing right now ("editing gutter.rs"); `None` while it
    /// waits.
    pub activity: Option<SharedString>,
}

/// A question the card hands to the agents (Explain, Fix now, Ask
/// Worker) about 0-based `line`, to one agent when `agent` is set.
#[derive(Clone, Debug, PartialEq)]
pub struct HoverAsk {
    pub prompt: String,
    pub line: usize,
    pub agent: Option<SharedString>,
}

/// The agent's change at a 0-based line, if any.
pub type AgentNotes = Rc<dyn Fn(usize, &App) -> Option<AgentNote>>;
/// Where the card's questions go (the file pane routes them).
pub type AskAgents = Rc<dyn Fn(HoverAsk, &mut Window, &mut App)>;

/// Whose text the card is about, which decides where a hover comes from,
/// where the card hangs and how it closes.
enum Host {
    /// A file pane's editor: it says what is under the pointer and where
    /// that is on screen.
    Editor(Entity<EditorState>),
    /// Text someone else draws (the diff): hovers are handed over with the
    /// place of their name in the window ([`HoverCard::show`]).
    Placed(Rope),
}

/// A line of highlighted code.
pub(crate) type CodeLine = (SharedString, Vec<(Range<usize>, HighlightStyle)>);

/// A place in a file, 1-based.
#[derive(Clone, Debug)]
struct Place {
    path: PathBuf,
    line: u32,
    col: u32,
}

/// The language server's hover, as shown.
struct Shown {
    range: Range<usize>,
    hover: lsp::Hover,
    info: HoverInfo,
    /// The source text under the hover (`Queue`, `"render/queue.hpp"`).
    word: String,
    signature: Vec<CodeLine>,
    /// The documentation's code blocks, highlighted, in order.
    doc_code: Vec<Vec<CodeLine>>,
    definition: Option<Place>,
    /// Lines of the included file.
    include_lines: Option<usize>,
    /// How many places the language server found the symbol used.
    references: Option<usize>,
    _tasks: Vec<Task<()>>,
}

/// The problem under the pointer.
struct Problem {
    entry: Rc<DiagnosticEntry>,
    fixes: Vec<lsp::CodeAction>,
    _fetch: Option<Task<()>>,
}

/// A variable's value in the paused debugger's selected frame.
struct DebugValue {
    range: Range<usize>,
    name: String,
    value: String,
    type_: Option<String>,
    /// A struct's fields, name and value, opened in place.
    children: Vec<(String, String)>,
}

pub struct HoverCard {
    host: Host,
    /// Where the hovered name is in the window, for [`Host::Placed`].
    placed: Option<Bounds<Pixels>>,
    place: String,
    language: &'static str,
    doc: Option<Rc<LspDocument>>,
    workspace: WeakEntity<Workspace>,
    hover: Option<Shown>,
    problem: Option<Problem>,
    debug: Option<DebugValue>,
    /// The hover has had its value read from the paused debugger: it is
    /// read again at each pause, and stays so while the program runs
    /// between two of them.
    watched: bool,
    /// Paused, and the selected frame, when the value was read.
    debug_key: Option<(bool, Option<i64>)>,
    _debug_task: Option<Task<()>>,
    /// The file pane's agents: who changed a line, and where questions go.
    agents: Option<(AgentNotes, AskAgents)>,
    /// Held while the editor's own list (completion, code actions) is
    /// open: no card opens over it, in this pane or the one beside it.
    list: Option<floating::Afloat>,
    /// Where the pointer last was on the hovered symbol, for the way from
    /// there into the card.
    on_symbol: Rc<Cell<Option<Point<Pixels>>>>,
    /// Bumped each time the card appears, for its entrance.
    generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HoverCardEvent> for HoverCard {}

/// Whether `keystroke` going down is one a hover gives way to, shown or
/// still on its way: any key, but a modifier alone. For what waits for a
/// hover itself (the Changes pane asks the server before it has a card).
pub fn key_moves_on(keystroke: &Keystroke) -> bool {
    gate::key_closes(gate::Key { key: &keystroke.key, steps: false }, false)
}

impl HoverCard {
    pub fn new(request: HoverCardRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        request
            .editor
            .update(cx, |editor, _| editor.set_host_hover_cards(true));
        let debug_store = debugger::store(cx);
        let floating = floating::store(cx);
        let subscriptions = vec![
            cx.observe_in(&request.editor, window, |this, _, window, cx| this.sync(window, cx)),
            cx.observe(&debug_store, |this, _, cx| this.debugger_changed(cx)),
            cx.observe_in(&floating, window, |this, _, window, cx| this.others_changed(window, cx)),
            Self::close_on_keys(cx),
        ];
        Self {
            host: Host::Editor(request.editor),
            placed: None,
            place: request.place,
            language: request.language,
            doc: request.doc,
            workspace: request.workspace,
            hover: None,
            problem: None,
            debug: None,
            watched: false,
            debug_key: None,
            _debug_task: None,
            agents: None,
            generation: 0,
            list: None,
            on_symbol: Rc::default(),
            _subscriptions: subscriptions,
        }
    }

    /// A card for `text`, which no editor draws: the host asks the language
    /// server itself and hands each hover over with [`Self::show`].
    pub fn placed(
        place: String,
        language: &'static str,
        text: Rope,
        doc: Option<Rc<LspDocument>>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let debug_store = debugger::store(cx);
        let floating = floating::store(cx);
        Self {
            host: Host::Placed(text),
            placed: None,
            place,
            language,
            doc,
            workspace,
            hover: None,
            problem: None,
            debug: None,
            watched: false,
            debug_key: None,
            _debug_task: None,
            agents: None,
            list: None,
            on_symbol: Rc::default(),
            generation: 0,
            _subscriptions: vec![
                cx.observe(&debug_store, |this, _, cx| this.debugger_changed(cx)),
                cx.observe_in(&floating, window, |this, _, window, cx| this.others_changed(window, cx)),
                Self::close_on_keys(cx),
            ],
        }
    }

    /// Give the card the file pane's agents: `notes` says which agent
    /// changed a line (the card names it and offers to ask it), `ask`
    /// takes the card's questions to the agents. Without them Explain and
    /// Fix now ask the agents through the workspace.
    pub fn set_agents(&mut self, notes: AgentNotes, ask: AskAgents) {
        self.agents = Some((notes, ask));
    }

    /// On a [`Self::placed`] card: show `hover` under the name drawn at
    /// `trigger` (window coordinates). With something else open the card
    /// stays away and says it was dismissed.
    pub fn show(&mut self, hover: HoverPopoverState, trigger: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !gate::may_open(self.others(window, cx)) {
            self.hide(cx);
            cx.emit(HoverCardEvent::Dismissed);
            return;
        }
        let was_visible = self.is_visible();
        self.placed = Some(trigger);
        self.set_hover(Some(hover), window, cx);
        if !was_visible && self.is_visible() {
            self.generation = self.generation.wrapping_add(1);
        }
        cx.notify();
    }

    /// What else is open in the window, for [`gate::may_open`].
    fn others(&self, window: &Window, cx: &App) -> gate::Others {
        let floating::Open { menu, popover, list } = floating::open(window, cx);
        gate::Others {
            menu,
            popover,
            list,
            overlay: self
                .workspace
                .upgrade()
                .is_some_and(|workspace| workspace.read(cx).overlay_open(window, cx)),
        }
    }

    /// Something opened over the panes (rename when the server answers,
    /// without a key or a press): a card that is up goes.
    fn others_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_visible() && !gate::may_open(self.others(window, cx)) {
            self.dismiss(cx);
        }
    }

    /// A key going down closes the card, wherever the focus is: asked
    /// before the key reaches anything, so one that a list or the editor
    /// takes for itself closes it too.
    fn close_on_keys(cx: &mut Context<Self>) -> Subscription {
        let card = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            let _ = card.update(cx, |card, cx| card.key_went_down(&event.keystroke, window, cx));
        })
    }

    /// The card goes, and so does a hover still on its way (the wait
    /// before the server is asked, its answer): the key was for something
    /// else, which a card arriving after it would cover.
    fn key_went_down(&mut self, keystroke: &Keystroke, window: &Window, cx: &mut Context<Self>) {
        let key = gate::Key { key: &keystroke.key, steps: self.watched && debugger::steps(keystroke, window) };
        if gate::key_closes(key, self.watched) {
            self.dismiss(cx);
        }
    }

    /// On a [`Self::placed`] card: take it down. The host knows, so nothing
    /// is emitted.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if self.placed.take().is_some() {
            self.hover = None;
            self.debug = None;
            self.watched = false;
            self._debug_task = None;
            cx.notify();
        }
    }

    /// The text the hover is in.
    fn text(&self, cx: &App) -> Rope {
        match &self.host {
            Host::Editor(editor) => editor.read(cx).text().clone(),
            Host::Placed(text) => text.clone(),
        }
    }

    fn is_visible(&self) -> bool {
        self.problem.is_some() || self.shown().is_some()
    }

    /// The hover, when there is something to show of it.
    fn shown(&self) -> Option<&Shown> {
        self.hover
            .as_ref()
            .filter(|shown| !shown.info.is_empty() || self.debug.is_some())
    }

    /// Follow what the editor has under the pointer.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Host::Editor(editor) = &self.host else {
            return;
        };
        let editor = editor.clone();
        let list_open = {
            let editor = editor.read(cx);
            editor.completion_menu_state().open || editor.code_action_menu_state().open
        };
        if list_open != self.list.is_some() {
            self.list = list_open.then(|| floating::enter(floating::Kind::EditorList, window, cx));
            // Drawn again: the card is what marks the list on screen.
            cx.notify();
        }
        let under_pointer = {
            let editor = editor.read(cx);
            editor.hover_popover().is_some() || editor.diagnostic_popover().is_some()
        };
        // Text composed through an input method is typing with no key the
        // card hears of (the system keeps those keys to itself).
        let composing = under_pointer && editor.update(cx, |editor, cx| editor.marked_text_range(window, cx).is_some());
        if composing || (under_pointer && !gate::may_open(self.others(window, cx))) {
            // Something else is open, or going on: the editor forgets what
            // the pointer is on, and so does the card below.
            editor.update(cx, |editor, cx| {
                editor.clear_hover_state(cx);
                editor.clear_diagnostic_popover(cx);
            });
        }
        let (hover, diagnostic) = {
            let editor = editor.read(cx);
            let hover_same = match (self.hover.as_ref(), editor.hover_popover()) {
                (Some(shown), Some(state)) => shown.range == state.symbol_range && shown.hover == state.hover,
                (None, None) => true,
                _ => false,
            };
            let diagnostic = editor.diagnostic_popover();
            let problem_same = match (self.problem.as_ref(), diagnostic.as_ref()) {
                (Some(problem), Some(entry)) => Rc::ptr_eq(&problem.entry, entry) || *problem.entry == **entry,
                (None, None) => true,
                _ => false,
            };
            (
                (!hover_same).then(|| editor.hover_popover().cloned()),
                (!problem_same).then_some(diagnostic),
            )
        };
        if hover.is_none() && diagnostic.is_none() {
            return;
        }
        let was_visible = self.is_visible();
        if let Some(hover) = hover {
            self.set_hover(hover, window, cx);
        }
        if let Some(diagnostic) = diagnostic {
            self.set_problem(diagnostic, cx);
        }
        if !was_visible && self.is_visible() {
            self.generation = self.generation.wrapping_add(1);
        }
        cx.notify();
    }

    fn set_hover(&mut self, state: Option<HoverPopoverState>, window: &mut Window, cx: &mut Context<Self>) {
        self.debug = None;
        self.watched = false;
        self._debug_task = None;
        let Some(state) = state else {
            self.hover = None;
            return;
        };
        let rope = self.text(cx);
        let range = state.symbol_range.clone();
        let word = if range.end <= rope.len() && range.start <= range.end {
            rope.slice(range.clone()).to_string()
        } else {
            String::new()
        };
        let info = parse_hover(&state.hover);
        let theme = cx.theme().highlight_theme.clone();
        let signature = info
            .signature
            .as_ref()
            .map(|code| highlight_lines(&code.text, self.language, &theme))
            .unwrap_or_default();
        let doc_code = info
            .doc
            .iter()
            .filter_map(|block| match block {
                DocBlock::Code(code) => Some(highlight_lines(&code.text, self.language, &theme)),
                DocBlock::Text(_) => None,
            })
            .collect();

        let mut tasks = Vec::new();
        let include_path = info
            .include
            .as_ref()
            .and_then(|include| include.path.as_deref())
            .map(PathBuf::from);
        match include_path {
            Some(path) => tasks.push(self.count_lines(path, range.clone(), cx)),
            // Where the symbol (or a module without a path) is defined.
            None => {
                if let Some(doc) = self.doc.clone() {
                    let definitions = doc.definitions(&rope, range.start, window, cx);
                    let for_range = range.clone();
                    tasks.push(cx.spawn(async move |this, cx| {
                        let Ok(links) = definitions.await else {
                            return;
                        };
                        let Some(link) = links.into_iter().next() else {
                            return;
                        };
                        let Some(path) = dove_lsp::uri_to_path(&link.target_uri) else {
                            return;
                        };
                        let start = link.target_selection_range.start;
                        let place = Place {
                            path,
                            line: start.line + 1,
                            col: start.character + 1,
                        };
                        let _ = this.update(cx, |this, cx| {
                            let module = this.hover.as_ref().is_some_and(|shown| {
                                shown.range == for_range && shown.info.include.is_some()
                            });
                            if let Some(shown) = this.hover.as_mut().filter(|shown| shown.range == for_range) {
                                shown.definition = Some(place.clone());
                                cx.notify();
                            }
                            if module {
                                let task = this.count_lines(place.path, for_range, cx);
                                if let Some(shown) = this.hover.as_mut() {
                                    shown._tasks.push(task);
                                }
                            }
                        });
                    }));
                }
            }
        }
        // How many places use it, for the footer's References.
        if matches!(self.host, Host::Editor(_))
            && info.include.is_none()
            && let Some(doc) = self.doc.clone().filter(|doc| doc.has_references(cx))
        {
            let places = doc.references(&rope, range.start, cx);
            let for_range = range.clone();
            tasks.push(cx.spawn(async move |this, cx| {
                let Ok(places) = places.await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if let Some(shown) = this.hover.as_mut().filter(|shown| shown.range == for_range) {
                        shown.references = Some(places.len());
                        cx.notify();
                    }
                });
            }));
        }

        self.hover = Some(Shown {
            range,
            hover: state.hover,
            info,
            word,
            signature,
            doc_code,
            definition: None,
            include_lines: None,
            references: None,
            _tasks: tasks,
        });
        self.evaluate_in_debugger(cx);
    }

    /// Count `path`'s lines off the main thread, for the include header.
    fn count_lines(&self, path: PathBuf, range: Range<usize>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let lines = cx
                .background_executor()
                .spawn(async move { std::fs::read_to_string(&path).ok().map(|text| text.lines().count()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(shown) = this.hover.as_mut().filter(|shown| shown.range == range) {
                    shown.include_lines = lines;
                    cx.notify();
                }
            });
        })
    }

    fn set_problem(&mut self, entry: Option<Rc<DiagnosticEntry>>, cx: &mut Context<Self>) {
        let Some(entry) = entry else {
            self.problem = None;
            return;
        };
        let fetch = self.doc.clone().map(|doc| {
            let rope = self.text(cx);
            let actions = doc.code_actions(&rope, entry.range.clone(), cx);
            let for_entry = entry.clone();
            cx.spawn(async move |this, cx| {
                let actions = match actions.await {
                    Ok(actions) => actions,
                    Err(err) => {
                        log::debug!("code actions for the hover card failed: {err:#}");
                        return;
                    }
                };
                let _ = this.update(cx, |this, cx| {
                    if let Some(problem) = this.problem.as_mut().filter(|problem| Rc::ptr_eq(&problem.entry, &for_entry))
                    {
                        problem.fixes = actions
                            .into_iter()
                            .filter(|action| {
                                action
                                    .kind
                                    .as_ref()
                                    .is_none_or(|kind| kind.as_str().starts_with(lsp::CodeActionKind::QUICKFIX.as_str()))
                            })
                            .take(MAX_FIXES)
                            .collect();
                        cx.notify();
                    }
                });
            })
        });
        self.problem = Some(Problem {
            entry,
            fixes: Vec::new(),
            _fetch: fetch,
        });
    }

    /// The debugger paused, resumed or moved to another frame.
    fn debugger_changed(&mut self, cx: &mut Context<Self>) {
        let key = debugger::store::read(cx)
            .and_then(DebugStore::live)
            .map(|live| (live.is_paused(), live.selected_frame().map(|frame| frame.id)));
        if key == self.debug_key {
            return;
        }
        self.debug_key = key;
        if key.is_none() {
            // The session is over: there is no value to wait for.
            self.watched = false;
        }
        if self.hover.is_some() {
            self.evaluate_in_debugger(cx);
            cx.notify();
        }
    }

    /// While the debugger is paused, read the hovered name in the selected
    /// frame.
    fn evaluate_in_debugger(&mut self, cx: &mut Context<Self>) {
        self.debug = None;
        self._debug_task = None;
        let Some(shown) = self.hover.as_ref() else {
            return;
        };
        let expression = shown.word.trim().to_owned();
        let evaluable = !expression.is_empty()
            && expression
                .chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
            && expression.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$');
        let variable_like = shown.info.include.is_none()
            && shown.info.kind.as_deref().is_none_or(|kind| {
                matches!(
                    parse::role_of(kind),
                    NameRole::Variable | NameRole::Constant | NameRole::Plain
                ) && kind != "macro"
            });
        if !evaluable || !variable_like {
            return;
        }
        let Some(live) = debugger::store::read(cx)
            .and_then(DebugStore::live)
            .filter(|live| live.is_paused())
        else {
            return;
        };
        let Some(session) = live.session().cloned() else {
            return;
        };
        let frame_id = live.selected_frame().map(|frame| frame.id);
        let rust = live.is_rust();
        let range = shown.range.clone();
        let fallback_type = shown.info.type_.clone();
        self._debug_task = Some(cx.spawn(async move |this, cx| {
            let Ok(value) = session.evaluate(&expression, frame_id, "hover").await else {
                return;
            };
            let first_line = value.result.lines().next().unwrap_or_default().trim().to_owned();
            if first_line.is_empty() {
                return;
            }
            // Its fields, and in Rust theirs: Rust values are said from
            // them ("150ms", a niche type as its number), as the Variables
            // pane says them (`Live::shown`).
            let mut read: std::collections::HashMap<i64, Vec<Variable>> = std::collections::HashMap::new();
            if value.variables_reference > 0 {
                let fields: Vec<Variable> =
                    session.variables(value.variables_reference).await.unwrap_or_default().into_iter().take(VALUE_CHILDREN).collect();
                if rust {
                    for field in fields.iter().filter(|field| field.variables_reference > 0) {
                        if let Ok(inner) = session.variables(field.variables_reference).await {
                            read.insert(field.variables_reference, inner);
                        }
                    }
                }
                read.insert(value.variables_reference, fields);
            }
            let children = |reference: i64| read.get(&reference).map(Vec::as_slice);
            let said = |variable: &Variable| -> String {
                let text = if rust {
                    rust_values::summary(variable, &children).unwrap_or_else(|| variable.value.clone())
                } else {
                    variable.value.clone()
                };
                text.lines().next().unwrap_or_default().trim().to_owned()
            };
            let header = Variable {
                name: expression.clone(),
                value: first_line.clone(),
                type_: value.type_.clone(),
                variables_reference: value.variables_reference,
                ..Default::default()
            };
            let value_text = if rust { said(&header) } else { split_value(&first_line).0 };
            let type_ = value
                .type_
                .clone()
                .filter(|ty| !ty.is_empty())
                .map(|ty| if rust { rust_values::short_type(&ty) } else { ty })
                .or(fallback_type);
            let fields: Vec<(String, String)> = read
                .get(&value.variables_reference)
                .map(|fields| fields.iter().map(|field| (field.name.clone(), said(field))).collect())
                .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if this.hover.as_ref().is_some_and(|shown| shown.range == range) {
                    this.watched = true;
                    this.debug = Some(DebugValue {
                        range,
                        name: expression,
                        value: value_text,
                        type_,
                        children: fields,
                    });
                    cx.notify();
                }
            });
        }));
    }

    /// The text the card hangs under: the hovered symbol, else the problem.
    fn trigger(&self) -> Option<Range<usize>> {
        self.shown()
            .map(|shown| shown.range.clone())
            .or_else(|| self.problem.as_ref().map(|problem| problem.entry.range.clone()))
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        match &self.host {
            Host::Editor(editor) => editor.update(cx, |editor, cx| {
                editor.clear_hover_state(cx);
                editor.clear_diagnostic_popover(cx);
            }),
            Host::Placed(_) => {
                if self.placed.take().is_some() {
                    self.hover = None;
                    self.debug = None;
                    self.watched = false;
                    self._debug_task = None;
                    cx.emit(HoverCardEvent::Dismissed);
                    cx.notify();
                }
            }
        }
    }

    fn with_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| f(workspace, window, cx));
        });
    }

    // Actions.

    fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.hover.as_ref() else {
            return;
        };
        match shown.definition.clone() {
            Some(place) => {
                self.with_workspace(window, cx, move |workspace, window, cx| {
                    workspace.open_file_at(place.path, place.line, place.col, window, cx)
                });
            }
            None => {
                let start = shown.range.start;
                match &self.host {
                    // Not resolved (yet): the editor's own go to
                    // definition, from the symbol.
                    Host::Editor(editor) => {
                        editor.update(cx, |editor, cx| {
                            let position = editor.text().offset_to_position(start);
                            editor.focus(window, cx);
                            editor.set_cursor_position(position, window, cx);
                        });
                        window.dispatch_action(Box::new(GoToDefinition), cx);
                    }
                    Host::Placed(_) => cx.emit(HoverCardEvent::GoToDefinition(start)),
                }
            }
        }
        self.dismiss(cx);
    }

    fn find_references(&mut self, cx: &mut Context<Self>) {
        if let Some(shown) = self.hover.as_ref() {
            cx.emit(HoverCardEvent::FindReferences(shown.range.start));
        }
        self.dismiss(cx);
    }

    /// The 0-based line of byte `offset` in the hovered text.
    fn line_of(&self, offset: usize, cx: &App) -> usize {
        let rope = self.text(cx);
        rope.offset_to_point(offset.min(rope.len())).row
    }

    /// The agent's change on 0-based `line`, from the file pane.
    fn note_at(&self, line: usize, cx: &App) -> Option<AgentNote> {
        self.agents.as_ref().and_then(|(notes, _)| notes(line, cx))
    }

    /// The problem's line, 0-based.
    fn problem_line(problem: &Problem) -> usize {
        problem.entry.diagnostic.range.start.line as usize
    }

    /// Hand `ask` to the file pane's agents; a card without them sends
    /// `fallback` (a prompt with the code in it) through the workspace.
    fn ask_agents(&mut self, ask: HoverAsk, fallback: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        match self.agents.as_ref().map(|(_, route)| route.clone()) {
            Some(route) => window.defer(cx, move |window, cx| route(ask, window, cx)),
            None => {
                if let Some(prompt) = fallback {
                    self.with_workspace(window, cx, move |workspace, window, cx| workspace.ask_agent(prompt, window, cx));
                }
            }
        }
        self.dismiss(cx);
    }

    /// Explain: the symbol to the agents.
    fn explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.hover.as_ref() else {
            return;
        };
        let name = if shown.info.name.is_empty() { shown.word.clone() } else { shown.info.name.clone() };
        let ask = HoverAsk { prompt: format!("Explain `{name}`."), line: self.line_of(shown.range.start, cx), agent: None };
        let fallback = self.symbol_prompt(cx);
        self.ask_agents(ask, fallback, window, cx);
    }

    /// Fix now: the agents fix the problem.
    fn fix_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(problem) = self.problem.as_ref() else {
            return;
        };
        // In the editor, Fix with AI writes the fix in place, as a change
        // to keep or undo ("Ask AI inside the editor" › Fix a problem).
        if matches!(self.host, Host::Editor(_)) {
            let line = Self::problem_line(problem);
            let instruction = format!("Fix this {}.", problem_said(&problem.entry));
            cx.emit(HoverCardEvent::FixWithAi { lines: line..line + 1, instruction });
            self.dismiss(cx);
            return;
        }
        let ask = HoverAsk {
            prompt: format!("Fix this {}.", problem_said(&problem.entry)),
            line: Self::problem_line(problem),
            agent: None,
        };
        let fallback = self.problem_prompt(cx);
        self.ask_agents(ask, fallback, window, cx);
    }

    /// Explain the problem in place, under its line.
    fn explain_problem(&mut self, cx: &mut Context<Self>) {
        let Some(problem) = self.problem.as_ref() else {
            return;
        };
        let line = Self::problem_line(problem);
        let question = format!("Explain this {} and what would fix it.", problem_said(&problem.entry));
        cx.emit(HoverCardEvent::Explain { lines: line..line + 1, question });
        self.dismiss(cx);
    }

    /// Ask the agent that wrote the problem's line about it.
    fn ask_writer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(problem) = self.problem.as_ref() else {
            return;
        };
        let line = Self::problem_line(problem);
        let Some(note) = self.note_at(line, cx) else {
            return;
        };
        let ask = HoverAsk {
            prompt: format!("The line you changed has this {}. What's your plan for it?", problem_said(&problem.entry)),
            line,
            agent: Some(note.agent),
        };
        self.ask_agents(ask, None, window, cx);
    }

    /// Quick fix: the language server's fixes for the problem, in the
    /// quick-fix menu with the cursor on it.
    fn quick_fix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Host::Editor(editor), Some(problem)) = (&self.host, self.problem.as_ref()) else {
            return;
        };
        let start = problem.entry.range.start;
        editor.update(cx, |editor, cx| {
            let position = editor.text().offset_to_position(start);
            editor.focus(window, cx);
            editor.set_cursor_position(position, window, cx);
        });
        self.dismiss(cx);
        window.dispatch_action(Box::new(crate::actions::QuickFix), cx);
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        let Some(debug) = self.debug.as_ref() else {
            return;
        };
        let name = debug.name.clone();
        debugger::store(cx).update(cx, |store, cx| store.add_watch(name, cx));
        self.dismiss(cx);
    }

    fn copy_value(&mut self, cx: &mut Context<Self>) {
        if let Some(debug) = self.debug.as_ref() {
            cx.write_to_clipboard(ClipboardItem::new_string(debug.value.clone()));
        }
        self.dismiss(cx);
    }

    fn open_include(&mut self, beside: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.shown().and_then(include_file) else {
            return;
        };
        self.with_workspace(window, cx, move |workspace, window, cx| {
            if beside {
                workspace.open_file_split(path, window, cx)
            } else {
                workspace.open_file(path, window, cx)
            }
        });
        self.dismiss(cx);
    }

    /// "Explain `kestrel::render::Queue` (class) …" with its declaration,
    /// documentation and the code around the hover.
    fn symbol_prompt(&self, cx: &App) -> Option<String> {
        let shown = self.hover.as_ref()?;
        let rope = &self.text(cx);
        let row = rope.offset_to_point(shown.range.start.min(rope.len())).row;
        let info = &shown.info;
        let name = if info.name.is_empty() { shown.word.as_str() } else { info.name.as_str() };
        let kind = info.kind.as_deref().map(|kind| format!(" ({kind})")).unwrap_or_default();
        let mut question = format!("Explain `{name}`{kind}, used at `{}:{}`.\n", self.place, row + 1);
        if let Some(debug) = &self.debug {
            question.push_str(&format!(
                "\nThe debugger is paused; in the selected frame `{}` = `{}`.\n",
                debug.name, debug.value
            ));
        }
        let mut parts = vec![Part::Text(question)];
        if let Some(signature) = &info.signature {
            parts.push(Part::Declaration {
                language: self.language.to_owned(),
                code: signature.text.clone(),
            });
        }
        let doc: Vec<&str> = info
            .doc
            .iter()
            .filter_map(|block| match block {
                DocBlock::Text(text) => Some(text.as_str()),
                DocBlock::Code(_) => None,
            })
            .collect();
        if !doc.is_empty() {
            parts.push(Part::Text(format!(
                "\nIts documentation:\n\n> {}\n",
                doc.join("\n\n").replace('\n', "\n> ")
            )));
        }
        parts.push(quick_fix::code_lines(rope, row, row, &self.place, self.language));
        Some(code_context::text(&parts))
    }

    /// The quick fix menu's Explain prompt for the problem under the pointer.
    fn problem_prompt(&self, cx: &App) -> Option<String> {
        let problem = self.problem.as_ref()?;
        let entry = &problem.entry;
        let rope = &self.text(cx);
        let line = entry.diagnostic.range.start.line + 1;
        let col = entry.diagnostic.range.start.character + 1;
        let severity = match entry.severity {
            DiagnosticSeverity::Error => "error",
            DiagnosticSeverity::Warning => "warning",
            DiagnosticSeverity::Info => "note",
            DiagnosticSeverity::Hint => "hint",
        };
        let source = entry.source.as_deref().unwrap_or("the compiler");
        let code = entry.code.as_deref().map(|code| format!(" {code}")).unwrap_or_default();
        let row = line.saturating_sub(1) as usize;
        let question = format!(
            "Explain this {severity}{code} from {source} at `{}:{line}:{col}` and how to fix it:\n\n> {}\n",
            self.place,
            entry.message.replace('\n', "\n> "),
        );
        Some(code_context::text(&[
            Part::Text(question),
            quick_fix::code_lines(rope, row, row, &self.place, self.language),
        ]))
    }

    // Rendering.

    fn render_card(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let theme = cx.theme().highlight_theme.clone();
        let viewport = window.viewport_size();
        let shown = self.shown();
        let value = self.value_shown();
        let wide = if value.is_some() {
            VALUE_WIDTH
        } else if self.problem.is_some() {
            PROBLEM_WIDTH
        } else {
            WIDTH
        };
        let width = px(wide).min(viewport.width - px(EDGE * 2.)).max(px(240.));
        let fade = motion::duration(FADE_IN, cx);
        let rise = move |card: Stateful<Div>, delta: f32| card.opacity(delta).top(px(RISE * (1. - delta)));
        if let Some(debug) = value {
            return self
                .render_value(debug, &t, cx)
                .w(width)
                .with_animation(("hover-card-in", self.generation), Animation::new(fade).with_easing(ease_out_quint()), rise)
                .into_any_element();
        }
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(problem) = &self.problem {
            sections.extend(self.render_problem(problem, &t, cx));
            if shown.is_some() {
                sections.push(divider(&t));
            }
        }
        if let Some(shown) = shown {
            if shown.info.include.is_some() {
                self.render_include(shown, &mut sections, &t, &theme, cx);
            } else {
                self.render_symbol(shown, &mut sections, &t, &theme, cx);
            }
        }

        v_flex()
            .id("hover-card")
            .occlude()
            .relative()
            .w(width)
            .max_h(viewport.height - px(EDGE * 2.))
            .rounded(px(RADIUS))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .shadow(vec![Tokens::drop_shadow(&t, 12., 32., 0xb0)])
            .font_family(t.ui_font.clone())
            .text_size(px(12.5))
            .text_color(t.text)
            .cursor_default()
            .children(sections)
            .with_animation(("hover-card-in", self.generation), Animation::new(fade).with_easing(ease_out_quint()), rise)
            .into_any_element()
    }

    /// "Hover on a problem": the message and its code, the agent who wrote
    /// the line, then Fix now, Quick fix, Ask the agent and the source.
    fn render_problem(&self, problem: &Problem, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let entry = &problem.entry;
        let color = match entry.severity {
            DiagnosticSeverity::Error => t.red,
            DiagnosticSeverity::Warning => t.yellow,
            DiagnosticSeverity::Info | DiagnosticSeverity::Hint => t.blue,
        };
        let icon = match entry.severity {
            DiagnosticSeverity::Error | DiagnosticSeverity::Warning => IconName::TriangleAlert,
            DiagnosticSeverity::Info | DiagnosticSeverity::Hint => IconName::Info,
        };
        let (title, detail) = split_message(&entry.message);
        // An unknown function: the call that needs it (13675).
        let call = {
            let rope = self.text(cx);
            let start = entry.range.start.min(rope.len());
            let row = rope.offset_to_point(start).row;
            let line_start = rope.line_start_offset(row);
            let line = rope.slice_line(row).to_string();
            parse::missing_call_detail(&entry.message, &line, start - line_start..entry.range.end.max(start) - line_start)
        };
        let wrote = if call.is_some() { "this call" } else { "this line" };
        let detail = call.or(detail);
        let note = self.note_at(Self::problem_line(problem), cx);
        let mut parts = vec![
            v_flex()
                .w_full()
                .flex_none()
                .pt(px(10.))
                .pb(px(10.))
                .px(px(12.))
                .gap(px(6.))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(7.))
                        .child(Icon::new(icon).flex_none().size(px(12.)).text_color(color))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(title),
                        )
                        .child(div().flex_1())
                        .when_some(entry.code.clone(), |this, code| {
                            this.child(
                                div()
                                    .flex_none()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                                    .child(code),
                            )
                        }),
                )
                .when_some(detail, |this, detail| {
                    this.child(
                        div()
                            .w_full()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(t.text_secondary)
                            .child(detail),
                    )
                })
                .into_any_element(),
        ];
        if let Some(note) = &note {
            parts.push(
                h_flex()
                    .w_full()
                    .flex_none()
                    .py(px(8.))
                    .px(px(12.))
                    .gap(px(8.))
                    .bg(with_alpha(note.role.color(t), 0x14))
                    .child(role_icon(note.role, 13., t).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(t.text)
                            .child(note_text(note, wrote)),
                    )
                    .into_any_element(),
            );
        }
        let mut actions = vec![
            footer_button("hover-fix-now", Some(IconName::Sparkles), "Fix with AI", None, true, t)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.fix_now(window, cx);
                }))
                .into_any_element(),
        ];
        if matches!(self.host, Host::Editor(_)) {
            actions.push(
                footer_button("hover-explain-problem", None, "Explain", None, false, t)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.explain_problem(cx);
                    }))
                    .into_any_element(),
            );
            actions.push(
                footer_button(
                    "hover-quick-fix",
                    None,
                    "Quick fix",
                    Some(concat!(crate::actions::secondary_name!(), " .").into()),
                    false,
                    t,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.quick_fix(window, cx);
                }))
                .into_any_element(),
            );
        }
        if let Some(note) = &note {
            actions.push(
                footer_button("hover-ask-writer", None, &format!("Ask {}", note.role.label()), None, false, t)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.ask_writer(window, cx);
                    }))
                    .into_any_element(),
            );
        }
        let source = entry.source.clone().map(|source| {
            div().flex_none().text_size(px(12.)).text_color(t.text_faint).child(source).into_any_element()
        });
        parts.push(footer(actions, source, t));
        parts
    }

    /// "Hover on a symbol": the container and the signature in mono, the
    /// documentation and who added the line, then Go to definition,
    /// References and Explain.
    fn render_symbol(
        &self,
        shown: &Shown,
        sections: &mut Vec<AnyElement>,
        t: &Tokens,
        theme: &HighlightTheme,
        cx: &mut Context<Self>,
    ) {
        let info = &shown.info;
        let note = self.note_at(self.line_of(shown.range.start, cx), cx);
        let added = note.as_ref().map(|note| agent_row(note, t));
        if let Some(markdown) = &info.fallback {
            sections.push(
                div()
                    .id("hover-card-markdown")
                    .w_full()
                    .px(px(12.))
                    .py(px(10.))
                    .max_h(px(DOC_MAX_HEIGHT * 1.5))
                    .overflow_y_scroll()
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(TextView::markdown("hover-card-fallback", markdown.clone()))
                    .children(added)
                    .into_any_element(),
            );
        } else {
            let name = if info.name.is_empty() { shown.word.as_str() } else { info.name.as_str() };
            let container = container_of(name).map(str::to_owned).or_else(|| info.kind.clone());
            // A name with no declaration shows itself in the code's place.
            let name_only = shown.signature.is_empty().then(|| {
                let line: CodeLine = (SharedString::from(name.to_owned()), Vec::new());
                vec![line]
            });
            let code = name_only.as_deref().unwrap_or(&shown.signature);
            sections.push(
                v_flex()
                    .w_full()
                    .flex_none()
                    .pt(px(10.))
                    .pb(px(8.))
                    .px(px(12.))
                    .gap(px(2.))
                    .when_some(container, |this, container| {
                        this.child(
                            div()
                                .w_full()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .text_color(t.text_muted)
                                .child(container),
                        )
                    })
                    .child(code_lines(code, t))
                    .into_any_element(),
            );
            if let Some(value) = &info.value {
                let (value, hex) = split_value(value);
                let server = self
                    .doc
                    .as_ref()
                    .and_then(|doc| doc.server_name(cx))
                    .map(SharedString::new_static);
                sections.push(value_well(IconName::Hash, t.text_muted, value, hex, server, t, theme).mb(px(8.)).into_any_element());
            }
            if let Some(doc) = self.render_doc(shown, added, t) {
                sections.push(divider(t));
                sections.push(doc);
            }
        }
        let mut actions = Vec::new();
        if self.doc.is_some() {
            actions.push(
                footer_button("hover-goto", None, "Go to definition", Some("F12".into()), false, t)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.go_to_definition(window, cx);
                    }))
                    .into_any_element(),
            );
        }
        // The references list hangs under an editor's text.
        if matches!(self.host, Host::Editor(_)) && self.doc.as_ref().is_some_and(|doc| doc.has_references(cx)) {
            let count = shown.references.map(|count| SharedString::from(count.to_string()));
            actions.push(
                footer_button("hover-references", None, "References", count, false, t)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.find_references(cx);
                    }))
                    .into_any_element(),
            );
        }
        let explain = footer_button("hover-explain", Some(IconName::Sparkles), "Explain", None, true, t)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.explain(window, cx);
            }))
            .into_any_element();
        sections.push(footer(actions, Some(explain), t));
    }

    /// The documentation, then `added` (who added the line); `None` with
    /// neither.
    fn render_doc(&self, shown: &Shown, added: Option<AnyElement>, t: &Tokens) -> Option<AnyElement> {
        if shown.info.doc.is_empty() && added.is_none() {
            return None;
        }
        let mut code = shown.doc_code.iter();
        let blocks: Vec<AnyElement> = shown
            .info
            .doc
            .iter()
            .map(|block| match block {
                DocBlock::Text(text) => div().w_full().child(paragraph(text, t)).into_any_element(),
                DocBlock::Code(_) => code
                    .next()
                    .map(|lines| code_well(lines, t).mx(px(0.)).into_any_element())
                    .unwrap_or_else(|| div().into_any_element()),
            })
            .collect();
        Some(
            div()
                .id("hover-card-doc")
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(12.))
                .pt(px(9.))
                .pb(px(10.))
                .max_h(px(DOC_MAX_HEIGHT))
                .overflow_y_scroll()
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(t.text)
                .children(blocks)
                .children(added)
                .into_any_element(),
        )
    }

    fn render_include(
        &self,
        shown: &Shown,
        sections: &mut Vec<AnyElement>,
        t: &Tokens,
        theme: &HighlightTheme,
        cx: &mut Context<Self>,
    ) {
        let info = &shown.info;
        let Some(include) = info.include.as_ref() else {
            return;
        };
        // The include as written (`render/queue.hpp`), when it names the file.
        let spelled = {
            let rope = self.text(cx);
            let row = rope.offset_to_point(shown.range.start.min(rope.len())).row;
            let line = rope.slice_line(row).to_string();
            line.split_once(['"', '<'])
                .and_then(|(_, rest)| rest.split_once(['"', '>']).map(|(path, _)| path.to_owned()))
                .filter(|_| line.trim_start().starts_with('#'))
                .unwrap_or_else(|| shown.word.trim().trim_matches(['"', '<', '>', '\'']).to_owned())
        };
        let leaf = include.name.rsplit(['/', '\\']).next().unwrap_or(&include.name);
        let name = if !spelled.is_empty() && spelled.ends_with(leaf) { spelled } else { include.name.clone() };
        let file = include_file(shown);
        let kind = file.as_deref().map_or("module", file_kind);
        let detail = match shown.include_lines {
            Some(1) => format!("{kind} · 1 line"),
            Some(lines) => format!("{kind} · {lines} lines"),
            None => kind.to_owned(),
        };
        sections.push(
            h_flex()
                .w_full()
                .flex_none()
                .h(px(34.))
                .px(px(12.))
                .gap(px(8.))
                .child(Icon::new(IconName::FileCode).size(px(14.)).text_color(role_color(NameRole::Type, theme, t)))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.5))
                        .text_color(t.text)
                        .child(name),
                )
                .child(div().flex_1())
                .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(detail))
                .into_any_element(),
        );
        if let Some(file) = &file {
            sections.push(
                div()
                    .w_full()
                    .px(px(12.))
                    .pb(px(10.))
                    .mt(px(-4.))
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(home_relative(file))
                    .into_any_element(),
            );
        }
        if !info.provides.is_empty() {
            let mut chips: Vec<AnyElement> = info
                .provides
                .iter()
                .map(|symbol| {
                    div()
                        .flex_none()
                        .h(px(20.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .bg(t.pill_bg)
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(role_color(symbol_role(symbol), theme, t))
                        .child(symbol.clone())
                        .into_any_element()
                })
                .collect();
            if info.more_provides > 0 {
                chips.push(
                    div()
                        .flex_none()
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(format!("and {} more", info.more_provides))
                        .into_any_element(),
                );
            }
            sections.push(divider(t));
            sections.push(
                v_flex()
                    .w_full()
                    .px(px(12.))
                    .pt(px(8.))
                    .pb(px(10.))
                    .gap(px(6.))
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child("Provides"))
                    .child(h_flex().flex_wrap().gap(px(6.)).children(chips))
                    .into_any_element(),
            );
        }
        if file.is_none() {
            return;
        }
        let open = footer_button("hover-open", Some(IconName::ExternalLink), "Open file", Some(concat!(crate::actions::secondary_name!(), "+Click").into()), false, t)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.open_include(false, window, cx);
            }))
            .into_any_element();
        let beside = footer_button("hover-open-beside", Some(IconName::SquareSplitHorizontal), "Open beside", None, false, t)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.open_include(true, window, cx);
            }))
            .into_any_element();
        sections.push(divider(t));
        sections.push(footer(vec![open, beside], None, t));
    }

    /// The paused debugger's value of the hovered name, when it was read
    /// for the hover still shown.
    fn value_shown(&self) -> Option<&DebugValue> {
        let shown = self.shown()?;
        self.debug.as_ref().filter(|debug| debug.range == shown.range)
    }

    /// "Hover a value in the code": the name, its type and value, a
    /// struct's fields under it, then Add to watch, Copy and Explain.
    fn render_value(&self, debug: &DebugValue, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let mono = t.mono_font.clone();
        let link = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_none()
                .cursor_pointer()
                .text_size(px(12.))
                .line_height(px(15.))
                .text_color(t.blue)
                .child(label)
        };
        v_flex()
            .id("hover-card")
            .occlude()
            .relative()
            .gap(px(6.))
            .pt(px(10.))
            .pb(px(10.))
            .px(px(12.))
            .rounded(px(RADIUS))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .shadow(vec![t.drop_shadow(12., 30., 0xb0)])
            .font_family(t.ui_font.clone())
            .cursor_default()
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_none()
                            .font_family(mono.clone())
                            .text_size(px(12.5))
                            .line_height(px(17.))
                            .text_color(t.syntax.keyword)
                            .child(debug.name.clone()),
                    )
                    .when_some(debug.type_.clone(), |this, ty| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .line_height(px(14.))
                                .text_color(t.text_muted)
                                .child(ty),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(12.5))
                            .line_height(px(17.))
                            .text_color(t.text)
                            .child(debug.value.clone()),
                    ),
            )
            .when(!debug.children.is_empty(), |this| {
                this.child(v_flex().w_full().gap(px(3.)).pt(px(2.)).pb(px(2.)).pl(px(14.)).children(
                    debug.children.iter().map(|(name, value)| {
                        h_flex()
                            .w_full()
                            .gap(px(6.))
                            .font_family(mono.clone())
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .child(div().flex_none().text_color(t.syntax.keyword).child(name.clone()))
                            .child(div().min_w_0().truncate().text_color(t.text).child(value.clone()))
                    }),
                ))
            })
            .child(
                h_flex()
                    .w_full()
                    .gap(px(12.))
                    .pt(px(6.))
                    .border_t_1()
                    .border_color(t.veil(0x12))
                    .child(link("hover-watch", "Add to watch").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.watch(cx);
                    })))
                    .child(link("hover-copy", "Copy").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.copy_value(cx);
                    })))
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .id("hover-explain")
                            .flex_none()
                            .gap(px(4.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .text_color(t.purple)
                            .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                            .child("Explain")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.explain(window, cx);
                            })),
                    ),
            )
    }
}

impl Render for HoverCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(list) = self.list.as_ref() {
            // The editor's own list is open: no card, and the mark that
            // says the list is on screen with this pane.
            return floating::mark(list).into_any_element();
        }
        let Some(trigger) = self.trigger().filter(|_| self.is_visible()) else {
            return Empty.into_any_element();
        };
        if !gate::may_open(self.others(window, cx)) {
            // Something opened while the card was up (a sheet, a menu):
            // the card goes rather than draw over it.
            cx.defer_in(window, |this, _, cx| this.dismiss(cx));
            return Empty.into_any_element();
        }
        let (anchor, close): (Anchor, Rc<dyn Fn(&mut App)>) = match &self.host {
            Host::Editor(editor) => {
                let closing = editor.clone();
                (
                    Anchor::Editor(editor.clone(), trigger),
                    Rc::new(move |cx| {
                        closing.update(cx, |editor, cx| {
                            editor.clear_hover_state(cx);
                            editor.clear_diagnostic_popover(cx);
                        })
                    }),
                )
            }
            Host::Placed(_) => {
                let Some(bounds) = self.placed else {
                    return Empty.into_any_element();
                };
                let card = cx.weak_entity();
                (
                    Anchor::Placed(bounds),
                    Rc::new(move |cx| {
                        let _ = card.update(cx, |card, cx| card.dismiss(cx));
                    }),
                )
            }
        };
        let card = self.render_card(window, cx);
        let value = self.value_shown().is_some();
        let inset = px(if value {
            VALUE_INSET
        } else if self.problem.is_some() {
            PROBLEM_INSET
        } else {
            INSET
        });
        let chip = !value
            && self.problem.is_none()
            && matches!(&self.host, Host::Editor(editor) if !editor.read(cx).hover_highlight());
        CardAnchor {
            anchor,
            inset,
            value,
            chip,
            close,
            on_symbol: self.on_symbol.clone(),
            card: Some(card),
        }
        .into_any_element()
    }
}

// Pieces.

/// The file an include hover opens: the server's path, else the module's
/// definition.
fn include_file(shown: &Shown) -> Option<PathBuf> {
    shown
        .info
        .include
        .as_ref()
        .and_then(|include| include.path.as_deref())
        .map(|path| PathBuf::from(path).components().collect::<PathBuf>())
        .filter(|path| path.is_file())
        .or_else(|| shown.definition.as_ref().map(|place| place.path.clone()))
}

/// "header", "source" or "module", by extension.
fn file_kind(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        // The standard library's headers have no extension.
        "" | "h" | "hh" | "hpp" | "hxx" | "h++" | "inc" | "inl" | "ipp" | "tpp" => "header",
        "c" | "cc" | "cpp" | "cxx" | "c++" | "m" | "mm" => "source",
        _ => "module",
    }
}

/// `path` with the home folder as `~`.
fn home_relative(path: &Path) -> String {
    let home = dove_home::home_dir();
    match home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// What a provided symbol's name looks like: `Queue` a type, `kMaxBatch`
/// or `MAX_BATCH` a constant, anything else a function.
fn symbol_role(symbol: &str) -> NameRole {
    let leaf = parse::split_qualified(symbol).1;
    let mut chars = leaf.chars();
    let first = chars.next().unwrap_or_default();
    let second = chars.next().unwrap_or_default();
    if leaf.ends_with("()") {
        NameRole::Function
    } else if (first == 'k' && second.is_uppercase())
        || (leaf.chars().any(char::is_alphabetic) && !leaf.chars().any(char::is_lowercase))
    {
        NameRole::Constant
    } else if first.is_uppercase() {
        NameRole::Type
    } else {
        NameRole::Function
    }
}

/// A name's colour from the editor's highlight theme.
fn role_color(role: NameRole, theme: &HighlightTheme, t: &Tokens) -> Hsla {
    let (key, fallback) = match role {
        NameRole::Type => ("type", t.syntax.type_),
        NameRole::Function => ("function", t.syntax.function),
        NameRole::Constant => ("constant", t.syntax.constant),
        NameRole::Module | NameRole::Variable | NameRole::Plain => return t.text,
    };
    theme.style(key).and_then(|style| style.color).unwrap_or(fallback)
}

/// A footer action ("Go to definition F12"): its label, and its key or
/// count in faint mono; `ai` in purple with its sparkles.
fn footer_button(
    id: &'static str,
    icon: Option<IconName>,
    label: &str,
    key: Option<SharedString>,
    ai: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let fg = if ai { t.purple } else { t.text_secondary };
    let hovered = if ai { t.purple } else { t.text };
    h_flex()
        .id(id)
        .flex_none()
        .min_w_0()
        .gap(px(5.))
        .cursor_pointer()
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(fg)
        .hover(move |style| style.text_color(hovered))
        .when_some(icon, |this, icon| this.child(Icon::new(icon).flex_none().size(px(13.)).text_color(fg)))
        .child(div().min_w_0().truncate().child(SharedString::from(label.to_owned())))
        .when_some(key, |this, key| {
            this.child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(t.text_faint)
                    .child(key),
            )
        })
}

/// The card's footer: its actions, then `trailing` at the right, on the
/// darker band the card's bottom corners round.
fn footer(actions: Vec<AnyElement>, trailing: Option<AnyElement>, t: &Tokens) -> AnyElement {
    h_flex()
        .w_full()
        .flex_none()
        .pt(px(7.))
        .pb(px(8.))
        .px(px(12.))
        .gap(px(14.))
        .bg(t.shade(0x26))
        .rounded_b(px(RADIUS - 1.))
        .children(actions)
        .child(div().flex_1())
        .children(trailing)
        .into_any_element()
}

fn divider(t: &Tokens) -> AnyElement {
    div().w_full().flex_none().h(px(1.)).bg(t.veil(0x14)).into_any_element()
}

/// The signature as the card shows it: highlighted mono lines, "…" past
/// [`MAX_CODE_LINES`].
fn code_lines(lines: &[CodeLine], t: &Tokens) -> Div {
    let more = lines.len() > MAX_CODE_LINES;
    div()
        .flex()
        .flex_col()
        .w_full()
        .overflow_hidden()
        .font_family(t.mono_font.clone())
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(t.code_text)
        .children(lines.iter().take(MAX_CODE_LINES).map(|(text, highlights)| {
            div()
                .whitespace_nowrap()
                .overflow_hidden()
                .child(StyledText::new(text.clone()).with_highlights(highlights.clone()))
        }))
        .when(more, |this| this.child(div().text_color(t.text_muted).child("…")))
}

/// "✎ Added by Worker 4 min ago · not kept yet".
fn agent_row(note: &AgentNote, t: &Tokens) -> AnyElement {
    h_flex()
        .gap(px(6.))
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(t.text_muted)
        .child(role_icon(note.role, 13., t).flex_none())
        .child(format!("Added by {} {}", note.role.label(), note.ago))
        .child("· not kept yet")
        .into_any_element()
}

/// The band under a problem on an agent's line: what the agent is doing
/// about it. `wrote` is "this line", or "this call" under an unknown
/// function (13675).
fn note_text(note: &AgentNote, wrote: &str) -> String {
    let role = note.role.label();
    match &note.activity {
        Some(activity) => {
            let mut chars = activity.chars();
            let activity: String = chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default();
            format!("{role} wrote {wrote} and is {activity} now. It should clear by itself.")
        }
        None => format!("{role} wrote {wrote} {} and is waiting for you.", note.ago),
    }
}

/// Where a qualified name lives (`dove_settings::GutterSettings` of
/// `dove_settings::GutterSettings::debounce`); `None` for a bare name.
fn container_of(name: &str) -> Option<&str> {
    let (prefix, _) = parse::split_qualified(name);
    let container = prefix.strip_suffix("::").or_else(|| prefix.strip_suffix('.')).unwrap_or(prefix);
    (!container.is_empty()).then_some(container)
}

/// A problem's message as its card shows it: the first line as the title
/// (rustc's unknown names said short, see [`problem_title`]), the rest
/// (the server's notes) under it.
fn split_message(message: &str) -> (String, Option<String>) {
    let message = message.trim();
    match message.split_once('\n') {
        Some((title, rest)) if !rest.trim().is_empty() => (problem_title(title.trim()), Some(rest.trim().to_owned())),
        _ => (problem_title(message), None),
    }
}

pub(crate) use parse::problem_title;

/// The problem said in a question: "error E0599: no function …".
fn problem_said(entry: &DiagnosticEntry) -> String {
    let severity = match entry.severity {
        DiagnosticSeverity::Error => "error",
        DiagnosticSeverity::Warning => "warning",
        DiagnosticSeverity::Info => "note",
        DiagnosticSeverity::Hint => "hint",
    };
    let code = entry.code.as_deref().map(|code| format!(" {code}")).unwrap_or_default();
    format!("{severity}{code}: {}", split_message(&entry.message).0)
}

/// The darker inset the signature and values sit in.
fn well(t: &Tokens) -> Div {
    // The design's inset is twice the agent cards' well.
    let inset = Hsla {
        a: (t.well_bg.a * 2.).min(1.),
        ..t.well_bg
    };
    div().mx(px(8.)).rounded(px(8.)).bg(inset)
}

fn code_well(lines: &[CodeLine], t: &Tokens) -> Div {
    let more = lines.len() > MAX_CODE_LINES;
    well(t)
        .flex()
        .flex_col()
        .px(px(10.))
        .py(px(8.))
        .overflow_hidden()
        .font_family(t.mono_font.clone())
        .text_size(px(12.5))
        .line_height(px(18.))
        .text_color(t.text)
        .children(lines.iter().take(MAX_CODE_LINES).map(|(text, highlights)| {
            div()
                .whitespace_nowrap()
                .overflow_hidden()
                .child(StyledText::new(text.clone()).with_highlights(highlights.clone()))
        }))
        .when(more, |this| this.child(div().text_color(t.text_muted).child("…")))
}

/// The value well: an icon, the value large, its hex form faint, and where
/// it came from on the right.
fn value_well(
    icon: IconName,
    icon_color: Hsla,
    value: String,
    hex: Option<String>,
    source: Option<SharedString>,
    t: &Tokens,
    theme: &HighlightTheme,
) -> Div {
    let hex = hex.filter(|hex| *hex != value);
    well(t)
        .flex()
        .flex_row()
        .items_center()
        .flex_none()
        .h(px(40.))
        .px(px(12.))
        .gap(px(10.))
        .child(Icon::new(icon).size(px(16.)).text_color(icon_color))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(t.mono_font.clone())
                .text_size(px(16.))
                .text_color(role_color(NameRole::Function, theme, t))
                .child(value),
        )
        .when_some(hex, |this, hex| {
            this.child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.line_number)
                    .child(hex),
            )
        })
        .child(div().flex_1())
        .when_some(source, |this, source| {
            this.child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(source))
        })
}

/// A documentation paragraph: secondary text with inline code in mono.
fn paragraph(text: &str, t: &Tokens) -> StyledText {
    let ui = font(t.ui_font.clone());
    let mono = font(t.mono_font.clone());
    let mut shown = String::with_capacity(text.len());
    let mut runs = Vec::new();
    for span in parse::inline_spans(text) {
        shown.push_str(&span.text);
        runs.push(TextRun {
            len: span.text.len(),
            font: if span.code { mono.clone() } else { ui.clone() },
            color: if span.code { t.text } else { t.text_secondary },
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(shown).with_runs(runs)
}

/// `text` in `language`, split into lines with their highlights (tabs as
/// four spaces).
pub(crate) fn highlight_lines(text: &str, language: &str, theme: &HighlightTheme) -> Vec<CodeLine> {
    let text = text.replace('\t', "    ");
    let mut highlighter = SyntaxHighlighter::new(language);
    let rope = Rope::from(text.as_str());
    highlighter.update(None, &rope, None);
    let styles = highlighter.styles(&(0..text.len()), theme);
    let mut lines = Vec::new();
    let mut start = 0;
    let mut first = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        while first < styles.len() && styles[first].0.end <= start {
            first += 1;
        }
        let mut spans = Vec::new();
        for (range, style) in &styles[first..] {
            if range.start >= end {
                break;
            }
            let from = range.start.max(start);
            let to = range.end.min(end);
            if from < to {
                spans.push((from - start..to - start, *style));
            }
        }
        // An empty line still takes its row.
        let shown = if line.is_empty() { " ".to_owned() } else { line.to_owned() };
        lines.push((SharedString::from(shown), spans));
        start = end + 1;
    }
    lines
}

/// Places the card under its symbol (above when there is no room below),
/// inside the window, above everything else, and closes it as
/// [`gate::pointer_closes`] says: it stays while the pointer is on the
/// symbol, the card or on its way between them.
struct CardAnchor {
    anchor: Anchor,
    /// How far left of the anchor the card starts.
    inset: Pixels,
    /// The debugger's value card: above the word, which is lit.
    value: bool,
    /// A symbol card whose word the card lights (the editor doesn't).
    chip: bool,
    /// Takes the card down.
    close: Rc<dyn Fn(&mut App)>,
    /// Where the pointer last was on the symbol.
    on_symbol: Rc<Cell<Option<Point<Pixels>>>>,
    card: Option<AnyElement>,
}

/// What the card hangs under.
enum Anchor {
    /// A range of an editor's text, wherever the editor draws it.
    Editor(Entity<EditorState>, Range<usize>),
    /// A place in the window.
    Placed(Bounds<Pixels>),
}

struct AnchorLayout {
    bounds: Bounds<Pixels>,
    trigger: Bounds<Pixels>,
    /// The hovered word's highlight, under a value card or a symbol's
    /// chip.
    word: Option<Bounds<Pixels>>,
    card: Option<AnyElement>,
}

impl IntoElement for CardAnchor {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for CardAnchor {
    type RequestLayoutState = AnchorLayout;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = div().into_any_element().request_layout(window, cx);
        let trigger = match &self.anchor {
            Anchor::Editor(editor, range) => editor.read(cx).range_to_bounds(range),
            Anchor::Placed(bounds) => Some(*bounds),
        };
        let (Some(trigger), Some(card)) = (trigger, self.card.take()) else {
            return (
                layout_id,
                AnchorLayout {
                    bounds: Bounds::default(),
                    trigger: Bounds::default(),
                    word: None,
                    card: None,
                },
            );
        };
        let mut card = deferred(card).with_priority(PRIORITY).into_any_element();
        let size = card.layout_as_root(AvailableSpace::min_size(), window, cx);
        let viewport = window.viewport_size();
        let x = (trigger.left() - self.inset)
            .min(viewport.width - size.width - px(EDGE))
            .max(px(EDGE));
        let below = trigger.bottom() + px(GAP);
        let room_below = viewport.height - px(EDGE) - below;
        let room_above = trigger.top() - px(GAP) - px(EDGE);
        let word = (self.value || self.chip).then(|| {
            let outset = px(if self.value { 0. } else { CHIP_OUTSET });
            Bounds::new(
                point(trigger.left() - outset, trigger.center().y - px(WORD_HEIGHT / 2.)),
                gpui_kit::size(trigger.size.width + outset * 2., px(WORD_HEIGHT)),
            )
        });
        let y = match word.filter(|_| self.value) {
            // The value card sits above its word, else under it.
            Some(word) if word.top() - px(VALUE_GAP) - size.height >= px(EDGE) => word.top() - px(VALUE_GAP) - size.height,
            Some(_) => below,
            None if size.height <= room_below || room_below >= room_above => below,
            None => (trigger.top() - px(GAP) - size.height).max(px(EDGE)),
        };
        (
            layout_id,
            AnchorLayout {
                bounds: Bounds::new(point(x, y), size),
                trigger,
                word,
                card: Some(card),
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let origin = layout.bounds.origin;
        if let Some(card) = layout.card.as_mut() {
            window.with_absolute_element_offset(origin, |window| card.prepaint(window, cx));
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(card) = layout.card.as_mut() else {
            return;
        };
        if let Some(word) = layout.word {
            let alpha = if self.value { 0x1a } else { 0x14 };
            window.paint_quad(fill(word, tokens(cx).veil(alpha)).corner_radii(px(3.)));
        }
        card.paint(window, cx);

        let bounds = layout.bounds;
        let trigger = layout.trigger;
        // Where the pointer last was on this symbol: kept from frame to
        // frame, dropped with the symbol.
        let on_symbol = self.on_symbol.clone();
        on_symbol.set(gate::last_on_symbol(on_symbol.get(), window.mouse_position(), trigger));
        // A press outside the card closes it, and so does the wheel there:
        // it moves the text away from under the pointer.
        let close = self.close.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
            if phase.bubble() && gate::pointer_closes(gate::Pointer::Pressed(event.position), trigger, bounds) {
                close(cx);
            }
        });
        let close = self.close.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            let scrolled = gate::Pointer::Scrolled {
                at: event.position,
                by: event.delta.pixel_delta(window.line_height()),
            };
            if phase.bubble() && gate::pointer_closes(scrolled, trigger, bounds) {
                close(cx);
            }
        });
        let close = self.close.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            let to = event.position;
            on_symbol.set(gate::last_on_symbol(on_symbol.get(), to, trigger));
            let from = gate::left_from(on_symbol.get(), trigger);
            if phase.capture() {
                // On the way from the symbol to the card the editor would
                // hover what is under the pointer there: hold it off.
                if gate::held_off(from, to, trigger, bounds) {
                    cx.stop_propagation();
                }
                return;
            }
            if gate::pointer_closes(gate::Pointer::Moved { from, to }, trigger, bounds) {
                close(cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use core::prelude::v1::test;

    use gpui_kit::base::input::{CodeActionItem, Diagnostic};
    use gpui_kit::component::input::{Editor, HoverProvider};
    use gpui_test::VisualTestContext;

    use super::*;

    const TEXT: &str = "static BOOL device_write(HANDLE device);\n";

    /// An editor on [`TEXT`] in a window, and its hover card.
    fn editor_and_card(cx: &mut App) -> (WindowHandle<EditorState>, Entity<HoverCard>) {
        gpui_kit::init(cx);
        let mut card = None;
        let window = cx
            .open_window(WindowOptions::default(), |window, cx| {
                let editor = cx.new(|cx| EditorState::new(window, cx).default_value(TEXT));
                card = Some(cx.new(|cx| {
                    let request = HoverCardRequest {
                        editor: editor.clone(),
                        place: "src/device.c".into(),
                        language: "c",
                        doc: None,
                        workspace: WeakEntity::new_invalid(),
                    };
                    HoverCard::new(request, window, cx)
                }));
                editor
            })
            .expect("the test platform opens windows");
        (window, card.expect("the window was built"))
    }

    /// The pointer came to rest on `BOOL`, which the server does not know.
    fn rest_on_the_problem(window: WindowHandle<EditorState>, cx: &mut App) {
        let range = lsp::Position::new(0, 7)..lsp::Position::new(0, 11);
        let problem = DiagnosticEntry {
            range: 7..11,
            diagnostic: Diagnostic::new(range, "Unknown type name 'BOOL'").with_severity(DiagnosticSeverity::Error),
        };
        window
            .update(cx, |editor, _, cx| editor.present_diagnostic(problem, cx))
            .expect("the window is open");
    }

    /// Whether the editor still holds something under the pointer.
    fn under_pointer(window: WindowHandle<EditorState>, cx: &mut App) -> bool {
        window
            .update(cx, |editor, _, _| editor.diagnostic_popover().is_some() || editor.hover_popover().is_some())
            .expect("the window is open")
    }

    #[test]
    fn a_problem_under_the_pointer_opens_the_card_and_any_key_closes_it() {
        let cx = gpui_test::TestAppContext::single();
        let (window, card) = cx.update(editor_and_card);
        cx.update(|cx| rest_on_the_problem(window, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| card.read(cx).is_visible()));

        // Any key, wherever the focus is: here Down, which a list with
        // the focus would take for itself.
        cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| window.dispatch_keystroke(Keystroke::parse("down").expect("a key"), cx))
                .expect("the window is open")
        });
        cx.run_until_parked();
        assert!(!cx.update(|cx| card.read(cx).is_visible()));
        assert!(!cx.update(|cx| under_pointer(window, cx)));
    }

    fn press(key: &'static str, window: WindowHandle<EditorState>, cx: &mut App) {
        AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| window.dispatch_keystroke(Keystroke::parse(key).expect("a key"), cx))
            .expect("the window is open");
    }

    fn enter(kind: floating::Kind, window: WindowHandle<EditorState>, cx: &mut App) -> floating::Afloat {
        window
            .update(cx, |_, window, cx| floating::enter(kind, window, cx))
            .expect("the window is open")
    }

    #[test]
    fn the_card_stays_away_while_a_popover_is_open_in_the_window() {
        let cx = gpui_test::TestAppContext::single();
        let (window, card) = cx.update(editor_and_card);
        // Whichever pane opened it: a references list hangs over the pane
        // beside its own, the breakpoint editor over its own text.
        for kind in floating::Kind::ALL {
            let open = cx.update(|cx| enter(kind, window, cx));
            // The pointer, resting on an error line, moves a little.
            cx.update(|cx| rest_on_the_problem(window, cx));
            cx.run_until_parked();
            assert!(!cx.update(|cx| card.read(cx).is_visible()), "{kind:?}");
            assert!(!cx.update(|cx| under_pointer(window, cx)), "the editor forgets it too, {kind:?}");

            // Closed: the next move over the problem shows it.
            drop(open);
            cx.run_until_parked();
            assert!(!cx.update(|cx| card.read(cx).is_visible()), "not before the pointer moves");
            cx.update(|cx| rest_on_the_problem(window, cx));
            cx.run_until_parked();
            assert!(cx.update(|cx| card.read(cx).is_visible()), "{kind:?}");
            cx.update(|cx| press("escape", window, cx));
            cx.run_until_parked();
        }
    }

    #[test]
    fn a_popover_opening_closes_the_card() {
        let cx = gpui_test::TestAppContext::single();
        let (window, card) = cx.update(editor_and_card);
        cx.update(|cx| rest_on_the_problem(window, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| card.read(cx).is_visible()));

        // Rename opens when the server answers, without a key or a press.
        let _rename = cx.update(|cx| enter(floating::Kind::Rename, window, cx));
        cx.run_until_parked();
        assert!(!cx.update(|cx| card.read(cx).is_visible()));
        assert!(!cx.update(|cx| under_pointer(window, cx)));
    }

    /// Two files side by side, as two panes draw them: each its editor
    /// and the editor's card. `left_in_front` is whether the left one's tab
    /// is the one shown in its place.
    struct SideBySide {
        left: (Entity<EditorState>, Entity<HoverCard>),
        right: (Entity<EditorState>, Entity<HoverCard>),
        left_in_front: bool,
    }

    impl Render for SideBySide {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let pane = |(editor, card): &(Entity<EditorState>, Entity<HoverCard>)| {
                div().w_1_2().h_full().child(Editor::new(editor).h_full()).child(card.clone())
            };
            div()
                .size_full()
                .flex()
                .when(self.left_in_front, |panes| panes.child(pane(&self.left)))
                .child(pane(&self.right))
        }
    }

    fn side_by_side(cx: &mut App) -> WindowHandle<SideBySide> {
        gpui_kit::init(cx);
        crate::theme::init(crate::theme::ThemeId::ALL[0], cx);
        cx.open_window(WindowOptions::default(), |window, cx| {
            let mut pane = |place: &str| {
                let editor = cx.new(|cx| EditorState::new(window, cx).default_value(TEXT));
                let request = HoverCardRequest {
                    editor: editor.clone(),
                    place: place.into(),
                    language: "c",
                    doc: None,
                    workspace: WeakEntity::new_invalid(),
                };
                let card = cx.new(|cx| HoverCard::new(request, window, cx));
                (editor, card)
            };
            let (left, right) = (pane("src/device.c"), pane("src/main.c"));
            cx.new(|_| SideBySide { left, right, left_in_front: true })
        })
        .expect("the test platform opens windows")
    }

    #[test]
    fn the_card_stays_away_while_an_editors_own_list_is_on_screen() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(side_by_side);
        let ((left, card_left), (right, card_right)) = cx.update(|cx| {
            let panes = window.read(cx).expect("the window is open");
            (panes.left.clone(), panes.right.clone())
        });
        let rest = |editor: &Entity<EditorState>, cx: &mut App| {
            let range = lsp::Position::new(0, 7)..lsp::Position::new(0, 11);
            let problem = DiagnosticEntry { range: 7..11, diagnostic: Diagnostic::new(range, "Unknown type name 'BOOL'") };
            editor.update(cx, |editor, cx| editor.present_diagnostic(problem, cx));
        };
        let draw = |cx: &mut App| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                })
                .expect("the window is open")
        };
        let fix = CodeActionItem {
            provider_id: "test".into(),
            action: lsp::CodeAction { title: "Include <windows.h>".into(), ..Default::default() },
        };
        cx.update(|cx| left.update(cx, |editor, cx| editor.present_code_actions(vec![fix], cx)));
        cx.run_until_parked();
        // Over its own editor, and over the pane beside it: the list
        // hangs where its line is. However long it has been open.
        for _ in 0..3 {
            cx.update(draw);
            cx.update(|cx| rest(&left, cx));
            cx.update(|cx| rest(&right, cx));
            cx.run_until_parked();
            assert!(!cx.update(|cx| card_left.read(cx).is_visible()));
            assert!(!cx.update(|cx| left.read(cx).diagnostic_popover().is_some()), "the editor forgets it too");
            assert!(!cx.update(|cx| card_right.read(cx).is_visible()), "the pane beside");
        }

        // Another file is opened over the left one: its editor keeps its
        // list (it lost the focus with the list open), and nobody sees it.
        cx.update(|cx| {
            window
                .update(cx, |panes, _, cx| {
                    panes.left_in_front = false;
                    cx.notify();
                })
                .expect("the window is open")
        });
        cx.update(draw);
        cx.update(draw);
        assert!(cx.update(|cx| left.read(cx).code_action_menu_state().open), "the list is still open");
        cx.update(|cx| rest(&right, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| card_right.read(cx).is_visible()));
        cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| window.dispatch_keystroke(Keystroke::parse("escape").expect("a key"), cx))
                .expect("the window is open")
        });
        cx.run_until_parked();

        // Back in front and closed: both cards open again.
        cx.update(|cx| {
            window
                .update(cx, |panes, _, cx| {
                    panes.left_in_front = true;
                    panes.left.0.update(cx, |editor, cx| editor.dismiss_lsp_overlays(cx));
                    cx.notify();
                })
                .expect("the window is open")
        });
        cx.update(draw);
        cx.run_until_parked();
        cx.update(|cx| rest(&left, cx));
        cx.update(|cx| rest(&right, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| card_left.read(cx).is_visible()));
        assert!(cx.update(|cx| card_right.read(cx).is_visible()));
    }

    /// What the server says of `BOOL`.
    fn hover_of_bool() -> lsp::Hover {
        lsp::Hover {
            contents: lsp::HoverContents::Markup(lsp::MarkupContent {
                kind: lsp::MarkupKind::Markdown,
                value: "### typedef `BOOL`\n\n---\nA Win32 boolean.\n\n---\n```cpp\ntypedef int BOOL\n```".into(),
            }),
            range: Some(lsp::Range::new(lsp::Position::new(0, 7), lsp::Position::new(0, 11))),
        }
    }

    /// A language server that knows `BOOL`.
    struct Server;

    impl HoverProvider for Server {
        fn hover(&self, _: &Rope, _: usize, _: &mut Window, _: &mut App) -> Task<anyhow::Result<Option<lsp::Hover>>> {
            Task::ready(Ok(Some(hover_of_bool())))
        }
    }

    /// What a file pane draws: its editor and the editor's card.
    struct Pane {
        editor: Entity<EditorState>,
        card: Entity<HoverCard>,
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(Editor::new(&self.editor).h_full()).child(self.card.clone())
        }
    }

    #[test]
    fn a_key_gives_up_the_hover_that_is_on_its_way() {
        let cx = gpui_test::TestAppContext::single();
        let mut pane = None;
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeId::ALL[0], cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let editor = cx.new(|cx| EditorState::new(window, cx).default_value(TEXT));
                editor.update(cx, |editor, _| editor.lsp_mut().hover_provider = Some(Rc::new(Server)));
                let request = HoverCardRequest {
                    editor: editor.clone(),
                    place: "src/device.c".into(),
                    language: "c",
                    doc: None,
                    workspace: WeakEntity::new_invalid(),
                };
                let card = cx.new(|cx| HoverCard::new(request, window, cx));
                pane = Some((editor.clone(), card.clone()));
                cx.new(|_| Pane { editor, card })
            })
            .expect("the test platform opens windows")
        });
        let (editor, card) = pane.expect("the window was built");
        let mut cx = VisualTestContext::from_window(window.into(), &cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let on_the_text = cx.update(|_, cx| editor.read(cx).input_bounds().origin + point(px(24.), px(8.)));
        let rest = |cx: &mut VisualTestContext, nudge: f32| {
            cx.simulate_mouse_move(on_the_text + point(px(nudge), px(0.)), None, Modifiers::default());
        };
        // The editor waits before it asks, then the server answers.
        let arrive = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(Duration::from_millis(400));
            cx.run_until_parked();
        };

        // The pointer rests: the card comes.
        rest(&mut cx, 0.);
        assert!(!cx.update(|_, cx| card.read(cx).is_visible()), "not before the wait is over");
        arrive(&mut cx);
        assert!(cx.update(|_, cx| card.read(cx).is_visible()));
        cx.simulate_keystrokes("escape");
        assert!(!cx.update(|_, cx| card.read(cx).is_visible()));

        // It rests again, and a key goes down during the wait: no card
        // comes after it, over the list the key may have opened.
        rest(&mut cx, 1.);
        cx.simulate_keystrokes("right");
        arrive(&mut cx);
        assert!(!cx.update(|_, cx| card.read(cx).is_visible()));
        assert!(cx.update(|_, cx| editor.read(cx).hover_popover().is_none()));
    }

    /// `BOOL`'s value as the paused debugger gave it.
    fn value_of_bool() -> DebugValue {
        DebugValue {
            range: 7..11,
            name: "BOOL".into(),
            value: "1".into(),
            type_: Some("int".into()),
            children: Vec::new(),
        }
    }

    #[test]
    fn a_debugger_value_stays_through_the_keys_that_step_and_no_others() {
        let cx = gpui_test::TestAppContext::single();
        let (window, card) = cx.update(editor_and_card);
        cx.update(|cx| {
            cx.bind_keys([KeyBinding::new("f10", debugger::StepOver, None), KeyBinding::new("f11", debugger::StepInto, None)]);
        });
        let hover = |cx: &mut App| {
            window
                .update(cx, |editor, _, cx| editor.present_hover(7..11, hover_of_bool(), cx))
                .expect("the window is open");
        };
        // The paused debugger answered: the card shows the value.
        let watch = |cx: &mut App| {
            hover(cx);
            card.update(cx, |card, _| {
                card.watched = true;
                card.debug = Some(value_of_bool());
            });
        };
        cx.update(hover);
        cx.run_until_parked();
        cx.update(watch);
        assert!(cx.update(|cx| card.read(cx).is_visible()));

        // Stepping: the value is watched through it.
        for key in ["f10", "f11", "f10"] {
            cx.update(|cx| press(key, window, cx));
            cx.run_until_parked();
            assert!(cx.update(|cx| card.read(cx).is_visible()), "{key}");
            assert!(cx.update(|cx| card.read(cx).debug.is_some()), "{key}");
        }
        // Esc, typing and the caret close it like any card.
        for key in ["escape", "a", "down"] {
            cx.update(|cx| press(key, window, cx));
            cx.run_until_parked();
            assert!(!cx.update(|cx| card.read(cx).is_visible()), "{key}");
            cx.update(hover);
            cx.run_until_parked();
            cx.update(watch);
        }

        // Between two pauses the program runs and the value is not
        // shown: the card waits for the next one through the step keys.
        cx.update(|cx| card.update(cx, |card, _| card.debug = None));
        cx.update(|cx| press("f10", window, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| card.read(cx).is_visible()));
        cx.update(|cx| press("escape", window, cx));
        cx.run_until_parked();
    }

    #[test]
    fn a_card_with_no_debugger_value_is_closed_by_the_step_keys_too() {
        let cx = gpui_test::TestAppContext::single();
        let (window, card) = cx.update(editor_and_card);
        cx.update(|cx| {
            cx.bind_keys([KeyBinding::new("f10", debugger::StepOver, None), KeyBinding::new("f5", debugger::StartDebugging, None)]);
        });
        for key in ["f10", "f5"] {
            // A session is live and paused, as the card hears of it, and
            // the pointer is on a type: the debugger has no value for it.
            cx.update(|cx| {
                window
                    .update(cx, |editor, _, cx| editor.present_hover(7..11, hover_of_bool(), cx))
                    .expect("the window is open");
            });
            cx.run_until_parked();
            cx.update(|cx| card.update(cx, |card, _| card.debug_key = Some((true, Some(1)))));
            assert!(cx.update(|cx| card.read(cx).is_visible()));
            cx.update(|cx| press(key, window, cx));
            cx.run_until_parked();
            assert!(!cx.update(|cx| card.read(cx).is_visible()), "{key}");
        }
    }

    #[test]
    fn a_key_closes_a_placed_card_and_tells_its_host() {
        let cx = gpui_test::TestAppContext::single();
        let (window, _) = cx.update(editor_and_card);
        let heard = Rc::new(Cell::new(0));
        let (card, _events) = cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    let card = cx.new(|cx| {
                        HoverCard::placed("src/device.c".into(), "c", Rope::from(TEXT), None, WeakEntity::new_invalid(), window, cx)
                    });
                    let heard = heard.clone();
                    let events = cx.subscribe(&card, move |_, event: &HoverCardEvent, _| {
                        if matches!(event, HoverCardEvent::Dismissed) {
                            heard.set(heard.get() + 1);
                        }
                    });
                    (card, events)
                })
                .expect("the window is open")
        });
        // Nothing is shown: a key is none of the card's business (its
        // host gives up what it waits for by itself).
        cx.update(|cx| press("down", window, cx));
        cx.run_until_parked();
        assert_eq!(heard.get(), 0);

        cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    let hover = HoverPopoverState { symbol_range: 7..11, hover: hover_of_bool() };
                    let under = Bounds::new(point(px(60.), px(20.)), size(px(30.), px(21.)));
                    card.update(cx, |card, cx| card.show(hover, under, window, cx));
                })
                .expect("the window is open")
        });
        assert!(cx.update(|cx| card.read(cx).is_visible()));
        cx.update(|cx| press("shift", window, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| card.read(cx).is_visible()), "a modifier alone is not a key yet");
        cx.update(|cx| press("down", window, cx));
        cx.run_until_parked();
        assert!(!cx.update(|cx| card.read(cx).is_visible()));
        assert_eq!(heard.get(), 1);
    }

    #[test]
    fn what_is_open_and_not_on_screen_holds_no_card_back() {
        let cx = gpui_test::TestAppContext::single();
        let mut pane = None;
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeId::ALL[0], cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let editor = cx.new(|cx| EditorState::new(window, cx).default_value(TEXT));
                let request = HoverCardRequest {
                    editor: editor.clone(),
                    place: "src/main.c".into(),
                    language: "c",
                    doc: None,
                    workspace: WeakEntity::new_invalid(),
                };
                let card = cx.new(|cx| HoverCard::new(request, window, cx));
                pane = Some((editor.clone(), card.clone()));
                cx.new(|_| Pane { editor, card })
            })
            .expect("the test platform opens windows")
        });
        let (editor, card) = pane.expect("the window was built");
        let rest = |cx: &mut App| {
            let range = lsp::Position::new(0, 7)..lsp::Position::new(0, 11);
            let problem = DiagnosticEntry { range: 7..11, diagnostic: Diagnostic::new(range, "Unknown type name 'BOOL'") };
            editor.update(cx, |editor, cx| editor.present_diagnostic(problem, cx));
        };
        let draw = |cx: &mut App| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                })
                .expect("the window is open")
        };
        // The references list of a file whose tab is no longer in front,
        // and the completion list of an editor in it: open, and drawn by
        // nobody.
        let _elsewhere = cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    [floating::enter(floating::Kind::References, window, cx), floating::enter(floating::Kind::EditorList, window, cx)]
                })
                .expect("the window is open")
        });
        cx.update(rest);
        cx.run_until_parked();
        assert!(!cx.update(|cx| card.read(cx).is_visible()), "they opened this moment: they may be on their way");

        cx.update(draw);
        cx.update(draw);
        cx.update(rest);
        cx.run_until_parked();
        assert!(cx.update(|cx| card.read(cx).is_visible()));
    }

    #[test]
    fn text_composed_through_an_input_method_closes_the_card_like_typing() {
        let cx = gpui_test::TestAppContext::single();
        let (window, card) = cx.update(editor_and_card);
        cx.update(|cx| rest_on_the_problem(window, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| card.read(cx).is_visible()));

        // The system keeps the keys of a composition to itself: the
        // editor only gets the text being composed.
        cx.update(|cx| {
            window
                .update(cx, |editor, window, cx| editor.replace_and_mark_text_in_range(None, "に", None, window, cx))
                .expect("the window is open")
        });
        cx.run_until_parked();
        assert!(!cx.update(|cx| card.read(cx).is_visible()));
        assert!(!cx.update(|cx| under_pointer(window, cx)));
    }

    #[test]
    fn the_container_is_the_name_without_its_last_part() {
        assert_eq!(super::container_of("dove_settings::GutterSettings::debounce"), Some("dove_settings::GutterSettings"));
        assert_eq!(super::container_of("Queue.submit"), Some("Queue"));
        assert_eq!(super::container_of("std::vector<a::b>::push_back"), Some("std::vector<a::b>"));
        assert_eq!(super::container_of("debounce"), None);
    }

    #[test]
    fn a_problem_message_splits_into_its_title_and_notes() {
        assert_eq!(super::split_message("no function `on_save`\n"), ("no function `on_save`".to_owned(), None));
        assert_eq!(
            super::split_message("no function `on_save`\nhelp: there is `on_edit`"),
            ("no function `on_save`".to_owned(), Some("help: there is `on_edit`".to_owned()))
        );
    }

    #[test]
    fn the_agent_note_says_what_the_agent_is_doing_or_that_it_waits() {
        let mut note = super::AgentNote {
            role: crate::kit::Role::Worker,
            agent: "Worker1".into(),
            ago: "4 min ago".into(),
            activity: Some("Adding on_save".into()),
        };
        assert_eq!(super::note_text(&note, "this call"), "Worker wrote this call and is adding on_save now. It should clear by itself.");
        note.activity = None;
        assert_eq!(super::note_text(&note, "this line"), "Worker wrote this line 4 min ago and is waiting for you.");
    }
}
