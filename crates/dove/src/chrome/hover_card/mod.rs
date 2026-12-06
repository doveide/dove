//! The editor's hover card: one glass card for everything under the
//! pointer, drawn by dove instead of the editor's own hover and diagnostic
//! popovers (`EditorState::set_host_hover_cards`).
//!
//! Top to bottom: the problem under the pointer (a tinted band with its
//! quick fixes as pills and Explain), then the symbol (kind chip, qualified
//! name, a link to its definition, a constant value, the signature in a
//! highlighted code well, the documentation) and its actions (Go to
//! definition, References, Ask Flock). Over an `#include`, `use` or
//! `import` path the symbol part shows the file and what it provides; while
//! the debugger is paused, a variable's value in the selected frame.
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
    lsp::LspDocument,
    motion,
    panes::{
        agent::code_context::{self, Part},
        debug::{
            self as debugger,
            store::{Children, DebugStore, Live},
        },
    },
    theme::{Tokens, tokens},
    workspace::Workspace,
};

/// The card's width (the design's 440–470), kept inside the window.
const WIDTH: f32 = 460.;
/// Distance kept from the window's edges.
const EDGE: f32 = 8.;
/// Gap between the symbol and the card.
const GAP: f32 = 4.;
const RADIUS: f32 = 12.;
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
}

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
    /// "local", "param", …
    scope: SharedString,
    value: String,
    hex: Option<String>,
    type_: Option<String>,
    /// "Thread 1 · end_frame".
    place: Option<SharedString>,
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

        self.hover = Some(Shown {
            range,
            hover: state.hover,
            info,
            word,
            signature,
            doc_code,
            definition: None,
            include_lines: None,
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
        let frame = live.selected_frame();
        let frame_id = frame.map(|frame| frame.id);
        let place = match (live.thread_short(), frame.map(|frame| short_frame(&frame.name))) {
            (Some(thread), Some(frame)) if !frame.is_empty() => Some(format!("{thread} · {frame}").into()),
            (Some(thread), _) => Some(thread),
            (None, Some(frame)) => Some(frame.into()),
            (None, None) => None,
        };
        let scope = scope_of(live, &expression)
            .or_else(|| shown.info.kind.clone().map(SharedString::from))
            .unwrap_or(SharedString::new_static("value"));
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
            let (value_text, hex) = split_value(&first_line);
            let _ = this.update(cx, |this, cx| {
                if this.hover.as_ref().is_some_and(|shown| shown.range == range) {
                    this.watched = true;
                    this.debug = Some(DebugValue {
                        range,
                        name: expression,
                        scope,
                        value: value_text,
                        hex,
                        type_: value.type_.filter(|ty| !ty.is_empty()).or(fallback_type),
                        place,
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

    fn ask_flock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.symbol_prompt(cx) else {
            return;
        };
        self.with_workspace(window, cx, move |workspace, window, cx| workspace.ask_agent(prompt, window, cx));
        self.dismiss(cx);
    }

    fn explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.problem_prompt(cx) else {
            return;
        };
        self.with_workspace(window, cx, move |workspace, window, cx| workspace.ask_agent(prompt, window, cx));
        self.dismiss(cx);
    }

    fn apply_fix(&mut self, ix: usize, cx: &mut Context<Self>) {
        let (Some(doc), Some(action)) = (
            self.doc.clone(),
            self.problem.as_ref().and_then(|problem| problem.fixes.get(ix).cloned()),
        ) else {
            return;
        };
        let title = action.title.clone();
        let task = doc.perform(action, cx);
        cx.spawn(async move |_, _| {
            if let Err(err) = task.await {
                log::warn!("{title}: {err:#}");
            }
        })
        .detach();
        self.dismiss(cx);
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
        let width = px(WIDTH).min(viewport.width - px(EDGE * 2.)).max(px(240.));
        let shown = self.shown();
        let mut sections: Vec<AnyElement> = Vec::new();
        if let Some(problem) = &self.problem {
            sections.push(self.render_problem(problem, shown.is_none(), &t, cx));
            if shown.is_some() {
                sections.push(divider(&t));
            }
        }
        if let Some(shown) = shown {
            match &self.debug {
                Some(debug) if debug.range == shown.range => self.render_debug(debug, &mut sections, &t, &theme, cx),
                _ if shown.info.include.is_some() => self.render_include(shown, &mut sections, &t, &theme, cx),
                _ => self.render_symbol(shown, &mut sections, &t, &theme, cx),
            }
        }

        let fade = motion::duration(FADE_IN, cx);
        let glass = Hsla {
            a: t.popover_bg.a.max(0.94),
            ..t.popover_bg
        };
        v_flex()
            .id("hover-card")
            .occlude()
            .relative()
            .w(width)
            .max_h(viewport.height - px(EDGE * 2.))
            .rounded(px(RADIUS))
            .backdrop_blur(t.popover_blur)
            .bg(glass)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .text_size(px(12.5))
            .text_color(t.text)
            .cursor_default()
            .children(sections)
            .with_animation(
                ("hover-card-in", self.generation),
                Animation::new(fade).with_easing(ease_out_quint()),
                |card, delta| card.opacity(delta).top(px(RISE * (1. - delta))),
            )
            .into_any_element()
    }

    fn render_problem(&self, problem: &Problem, alone: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let entry = &problem.entry;
        let (color, icon) = match entry.severity {
            DiagnosticSeverity::Error => (t.danger, IconName::CircleX),
            DiagnosticSeverity::Warning => (t.warning, IconName::TriangleAlert),
            DiagnosticSeverity::Info | DiagnosticSeverity::Hint => (t.link, IconName::Info),
        };
        let source = entry.source.clone().unwrap_or_default();
        let mut pills: Vec<AnyElement> = problem
            .fixes
            .iter()
            .enumerate()
            .map(|(ix, action)| {
                let first = ix == 0;
                pill(("hover-fix", ix), IconName::WandSparkles, action.title.clone().into(), first, t)
                    .when(first, |this| this.child(quick_fix::kbd(t).child(concat!(crate::actions::secondary_name!(), " ."))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.apply_fix(ix, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        pills.push(
            pill("hover-explain", IconName::Sparkles, "Explain".into(), false, t)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.explain(window, cx);
                }))
                .into_any_element(),
        );
        let inner = px(RADIUS - 1.);
        v_flex()
            .w_full()
            .px(px(12.))
            .pt(px(11.))
            .pb(px(10.))
            .gap(px(8.))
            .bg(color.opacity(0.09))
            .rounded_t(inner)
            .when(alone, |this| this.rounded_b(inner))
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(8.))
                    .child(div().flex_none().pt(px(1.5)).child(Icon::new(icon).size(px(15.)).text_color(color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(t.text)
                            .child(entry.message.clone()),
                    )
                    .when(!source.is_empty(), |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .line_height(px(18.))
                                .text_color(t.text_muted)
                                .child(source),
                        )
                    }),
            )
            .child(h_flex().flex_wrap().gap(px(6.)).pl(px(23.)).children(pills))
            .into_any_element()
    }

    fn render_symbol(
        &self,
        shown: &Shown,
        sections: &mut Vec<AnyElement>,
        t: &Tokens,
        theme: &HighlightTheme,
        cx: &mut Context<Self>,
    ) {
        let info = &shown.info;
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
                    .text_color(t.text_secondary)
                    .child(TextView::markdown("hover-card-fallback", markdown.clone()))
                    .into_any_element(),
            );
        } else {
            let header_name = if info.name.is_empty() && info.kind.is_some() {
                shown.word.as_str()
            } else {
                info.name.as_str()
            };
            if !header_name.is_empty() || info.kind.is_some() {
                let location = shown
                    .definition
                    .as_ref()
                    .map(|place| {
                        let file = place
                            .path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        SharedString::from(format!("{file}:{}", place.line))
                    })
                    .or_else(|| {
                        info.provider
                            .as_deref()
                            .map(|provider| SharedString::from(provider.trim_matches(['"', '<', '>']).to_owned()))
                    });
                sections.push(
                    h_flex()
                        .w_full()
                        .flex_none()
                        .h(px(32.))
                        .px(px(12.))
                        .gap(px(8.))
                        .when_some(info.kind.clone(), |this, kind| this.child(kind_chip(kind, t)))
                        .child(qualified_name(header_name, info.role(), t, theme))
                        .child(div().flex_1())
                        .when_some(location, |this, location| {
                            this.child(
                                h_flex()
                                    .id("hover-card-definition")
                                    .flex_none()
                                    .gap(px(3.))
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .text_color(t.accent)
                                    .hover(|style| style.opacity(0.8))
                                    .child(location)
                                    .child(Icon::new(IconName::ArrowUpRight).size(px(12.)).text_color(t.accent))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.go_to_definition(window, cx);
                                    })),
                            )
                        })
                        .into_any_element(),
                );
            }
            if let Some(value) = &info.value {
                let (value, hex) = split_value(value);
                let server = self
                    .doc
                    .as_ref()
                    .and_then(|doc| doc.server_name(cx))
                    .map(SharedString::new_static);
                sections.push(value_well(IconName::Hash, t.text_muted, value, hex, server, t, theme).mb(px(8.)).into_any_element());
            }
            if !shown.signature.is_empty() {
                sections.push(code_well(&shown.signature, t).into_any_element());
            }
            let doc = self.render_doc(shown, t);
            let has_doc = doc.is_some();
            sections.extend(doc);
            if !has_doc {
                sections.push(div().h(px(8.)).into_any_element());
            }
        }
        if self.doc.is_none() {
            return;
        }
        let mut actions = vec![
            footer_button("hover-goto", IconName::ArrowRight, "Go to definition", Some("F12"), false, t)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.go_to_definition(window, cx);
                }))
                .into_any_element(),
        ];
        // The references list hangs under an editor's text.
        if matches!(self.host, Host::Editor(_)) && self.doc.as_ref().is_some_and(|doc| doc.has_references(cx)) {
            actions.push(
                footer_button("hover-references", IconName::Search, "References", Some("Shift+F12"), false, t)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.find_references(cx);
                    }))
                    .into_any_element(),
            );
        }
        let ask = footer_button("hover-ask-flock", IconName::Sparkles, "Ask Flock", None, true, t)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.ask_flock(window, cx);
            }))
            .into_any_element();
        sections.push(divider(t));
        sections.push(footer(actions, Some(ask)));
    }

    fn render_doc(&self, shown: &Shown, t: &Tokens) -> Option<AnyElement> {
        if shown.info.doc.is_empty() {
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
                .gap(px(6.))
                .px(px(12.))
                .pt(px(9.))
                .pb(px(10.))
                .max_h(px(DOC_MAX_HEIGHT))
                .overflow_y_scroll()
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(t.text_secondary)
                .children(blocks)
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
        let open = footer_button("hover-open", IconName::ExternalLink, "Open file", Some(concat!(crate::actions::secondary_name!(), "+Click")), false, t)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.open_include(false, window, cx);
            }))
            .into_any_element();
        let beside = footer_button("hover-open-beside", IconName::SquareSplitHorizontal, "Open beside", None, false, t)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.open_include(true, window, cx);
            }))
            .into_any_element();
        sections.push(divider(t));
        sections.push(footer(vec![open, beside], None));
    }

    fn render_debug(
        &self,
        debug: &DebugValue,
        sections: &mut Vec<AnyElement>,
        t: &Tokens,
        theme: &HighlightTheme,
        cx: &mut Context<Self>,
    ) {
        sections.push(
            h_flex()
                .w_full()
                .flex_none()
                .h(px(32.))
                .px(px(12.))
                .gap(px(8.))
                .child(kind_chip(debug.scope.to_string(), t))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.5))
                        .text_color(t.text)
                        .child(debug.name.clone()),
                )
                .child(div().flex_1())
                .when_some(debug.type_.clone(), |this, ty| {
                    this.child(
                        div()
                            .flex_none()
                            .max_w(px(180.))
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(role_color(NameRole::Type, theme, t))
                            .child(ty),
                    )
                })
                .into_any_element(),
        );
        sections.push(
            value_well(
                IconName::Bug,
                t.warning,
                debug.value.clone(),
                debug.hex.clone(),
                debug.place.clone(),
                t,
                theme,
            )
            .mb(px(8.))
            .into_any_element(),
        );
        let actions = vec![
            footer_button("hover-watch", IconName::Eye, "Watch", None, false, t)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.watch(cx);
                }))
                .into_any_element(),
            footer_button("hover-copy", IconName::Copy, "Copy value", None, false, t)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.copy_value(cx);
                }))
                .into_any_element(),
        ];
        let fix = self.problem.as_ref().and_then(|problem| problem.fixes.first()).map(|action| {
            footer_button("hover-debug-fix", IconName::WandSparkles, &action.title, None, true, t)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.apply_fix(0, cx);
                }))
                .into_any_element()
        });
        sections.push(divider(t));
        sections.push(footer(actions, fix));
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
        CardAnchor {
            anchor,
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

/// A frame's short name: `kestrel::render::Queue::end_frame(int)` → `end_frame`.
fn short_frame(name: &str) -> String {
    let name = name.split('(').next().unwrap_or(name).trim();
    let name = name.rsplit(['!', ' ']).next().unwrap_or(name);
    name.rsplit("::").next().unwrap_or(name).rsplit('.').next().unwrap_or(name).to_owned()
}

/// The variables scope `name` is in ("local", "param", …), from what the
/// debugger has read of the selected frame.
fn scope_of(live: &Live, name: &str) -> Option<SharedString> {
    live.scopes.iter().find_map(|scope| {
        let Some(Children::Loaded(variables)) = live.children.get(&scope.variables_reference) else {
            return None;
        };
        if !variables.iter().any(|variable| variable.name == name) {
            return None;
        }
        let hint = scope.presentation_hint.as_deref().unwrap_or_default();
        let label = scope.name.to_ascii_lowercase();
        Some(SharedString::new_static(if hint == "locals" || label.contains("local") {
            "local"
        } else if hint == "arguments" || label.contains("argument") || label.contains("param") {
            "param"
        } else if hint == "registers" || label.contains("register") {
            "register"
        } else if label.contains("global") || label.contains("static") {
            "global"
        } else {
            "value"
        }))
    })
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

/// `kestrel::render::` muted, then `Queue` in its syntax colour.
fn qualified_name(name: &str, role: NameRole, t: &Tokens, theme: &HighlightTheme) -> Div {
    let (prefix, leaf) = parse::split_qualified(name);
    let mut highlights = Vec::with_capacity(2);
    if !prefix.is_empty() {
        highlights.push((
            0..prefix.len(),
            HighlightStyle {
                color: Some(t.text_muted),
                ..Default::default()
            },
        ));
    }
    highlights.push((
        prefix.len()..prefix.len() + leaf.len(),
        HighlightStyle {
            color: Some(role_color(role, theme, t)),
            ..Default::default()
        },
    ));
    div()
        .min_w_0()
        .truncate()
        .font_family(t.mono_font.clone())
        .text_size(px(12.5))
        .text_color(t.text)
        .child(StyledText::new(SharedString::from(name.to_owned())).with_highlights(highlights))
}

/// The kind chip: muted on a faint pill.
fn kind_chip(kind: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .bg(t.pill_bg)
        .text_size(px(10.5))
        .text_color(t.text_muted)
        .child(kind.into())
}

/// A quick fix or Explain pill in the problem band.
fn pill(id: impl Into<ElementId>, icon: IconName, label: SharedString, primary: bool, t: &Tokens) -> Stateful<Div> {
    let (bg, icon_color) = if primary { (t.accent_tint, t.accent) } else { (t.pill_bg, t.text_secondary) };
    h_flex()
        .id(id)
        .flex_none()
        .max_w_full()
        .h(px(26.))
        .px(px(9.))
        .gap(px(6.))
        .rounded(px(7.))
        .cursor_pointer()
        .bg(bg)
        .hover(move |style| if primary { style.opacity(0.85) } else { style.bg(t.hover_bg) })
        .child(Icon::new(icon).size(px(13.)).text_color(icon_color))
        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(label))
}

/// A footer action: icon, label and its key in muted mono; `accent` for
/// the agent's.
fn footer_button(
    id: &'static str,
    icon: IconName,
    label: &str,
    key: Option<&'static str>,
    accent: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let (fg, icon_color) = if accent { (t.accent, t.accent) } else { (t.text, t.text_secondary) };
    let hover_bg = t.hover_bg;
    h_flex()
        .id(id)
        .flex_none()
        .min_w_0()
        .h(px(26.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(7.))
        .cursor_pointer()
        .when(accent, |this| this.bg(t.accent_tint).hover(|style| style.opacity(0.85)))
        .when(!accent, |this| this.hover(move |style| style.bg(hover_bg)))
        .child(Icon::new(icon).size(px(13.)).text_color(icon_color))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .text_color(fg)
                .child(SharedString::from(label.to_owned())),
        )
        .when_some(key, |this, key| {
            this.child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(t.line_number)
                    .child(key),
            )
        })
}

fn footer(actions: Vec<AnyElement>, trailing: Option<AnyElement>) -> AnyElement {
    h_flex()
        .w_full()
        .flex_none()
        .h(px(38.))
        .px(px(6.))
        .gap(px(4.))
        .children(actions)
        .child(div().flex_1())
        .children(trailing)
        .into_any_element()
}

fn divider(t: &Tokens) -> AnyElement {
    div().w_full().flex_none().h(px(1.)).bg(t.border).into_any_element()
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
                    card: None,
                },
            );
        };
        let mut card = deferred(card).with_priority(PRIORITY).into_any_element();
        let size = card.layout_as_root(AvailableSpace::min_size(), window, cx);
        let viewport = window.viewport_size();
        let x = (trigger.left() - px(10.))
            .min(viewport.width - size.width - px(EDGE))
            .max(px(EDGE));
        let below = trigger.bottom() + px(GAP);
        let room_below = viewport.height - px(EDGE) - below;
        let room_above = trigger.top() - px(GAP) - px(EDGE);
        let y = if size.height <= room_below || room_below >= room_above {
            below
        } else {
            (trigger.top() - px(GAP) - size.height).max(px(EDGE))
        };
        (
            layout_id,
            AnchorLayout {
                bounds: Bounds::new(point(x, y), size),
                trigger,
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
        crate::theme::init(crate::theme::ThemeId::ALL[0], Default::default(), cx);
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
            crate::theme::init(crate::theme::ThemeId::ALL[0], Default::default(), cx);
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
            scope: "local".into(),
            value: "1".into(),
            hex: None,
            type_: Some("int".into()),
            place: None,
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
            crate::theme::init(crate::theme::ThemeId::ALL[0], Default::default(), cx);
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
}
