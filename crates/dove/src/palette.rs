//! Ctrl K (frame "Top bar · Ctrl K, branch and settings"): one dropdown
//! that hangs under the top bar's command field, whose input sits in the
//! field ([`Palette::input_element`]).
//!
//! - Just opened, it lists what needs you (an agent's request, with Allow),
//!   where you were (the files and tasks you had in front) and what you
//!   run often.
//! - Typing a name lists everything that matches, grouped: files, the
//!   project's symbols (from its language servers), tasks, settings and
//!   commands, under a first row that asks AI about it (Tab).
//! - Typing a sentence offers to start a task with it (Enter; in which
//!   project, on which branch, in which mode, on which model) or to ask in
//!   the chat you're in (Tab), with what might be related below.
//! - A first character narrows it down and shows as a chip in the box
//!   ([`more`]): `?` lists them, `>` the commands, `@` the symbols of this
//!   file or the whole project, `:` goes to a line, `#` lists tasks, flows
//!   and runs. Tab asks AI and the short answer stays in the box; a name
//!   that matches nothing says what to try instead.
//!
//! Choosing a row closes the dropdown, gives focus back to the pane that
//! had it, and then runs the row, so pane-scoped actions (save, close)
//! reach the right pane.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{self, CommandSpec, binding_chips},
    agents::AgentSession,
    fuzzy,
    kit::{self, Control as _, Role},
    lsp::{self, LspDocument, Symbol},
    panes::{agents_panel, file_icon, sidebar::find, tests as test_panes},
    tasks::{self, Column, Permission, StartOptions, TaskSummary},
    theme::{Tokens, active_theme, tokens, with_alpha},
    workspace::Workspace,
};

mod more;

use more::{Answer, Badge, Lists};

/// The dropdown's width.
pub const WIDTH: Pixels = px(580.);
/// What the dropdown keeps clear of each side of the window.
const EDGE: Pixels = px(8.);

/// The dropdown's width in a window `viewport` wide: [`WIDTH`], narrower
/// when the window is, so it keeps [`EDGE`] from each side.
pub fn width_in(viewport: Pixels) -> Pixels {
    WIDTH.min(viewport - EDGE * 2.).max(px(0.))
}

/// The dropdown's left edge: centred on the command field's centre
/// `field_center`, kept inside a window `viewport` wide.
pub fn left_in(field_center: Pixels, viewport: Pixels) -> Pixels {
    let width = width_in(viewport);
    (field_center - width / 2.).min(viewport - width - EDGE).max(EDGE)
}

/// The list's tallest before it scrolls.
const LIST_MAX: Pixels = px(440.);
/// The dropdown's height around its list: the list's padding, the footer
/// of key hints and the border.
const AROUND_LIST: Pixels = px(48.);

/// The list's tallest in a window `viewport` tall: [`LIST_MAX`], shorter
/// when the window is, so the footer keeps [`EDGE`] from its bottom.
fn list_max_in(viewport: Pixels) -> Pixels {
    let top = crate::shell::top_bar::HEIGHT - px(4.);
    LIST_MAX.min(viewport - top - AROUND_LIST - EDGE).max(px(0.))
}
/// Rows listed per group while typing a name.
const PER_GROUP: usize = 3;
/// Rows listed for a prefix (`>`, `@`, `#`).
const PREFIX_ROWS: usize = 200;
/// "Where you were" and "Often" rows.
const RECENT_ROWS: usize = 3;
const OFTEN_ROWS: usize = 2;
/// Typing pauses this long before the language servers are asked.
const SYMBOL_DEBOUNCE: Duration = Duration::from_millis(120);
/// How often what was found is listed again while the project is read.
const READING_TICK: Duration = Duration::from_millis(500);
/// Key context of the field's input while the dropdown is open.
const KEY_CONTEXT: &str = "DoveFlight";

/// What a chord after Ctrl K runs.
#[derive(Clone, Copy)]
enum Chord {
    /// Settings ▸ Keyboard shortcuts.
    Shortcuts,
    Action(fn() -> Box<dyn Action>),
}

/// The chords Ctrl K starts: Ctrl K, then Ctrl and this key while the field
/// is still empty. No GPUI binding starts with Ctrl K, so Ctrl K opens the
/// dropdown at once and these are the dropdown's own keys; a plain letter
/// after Ctrl K is typing.
const CHORDS: [(&str, Chord); 4] = [
    ("s", Chord::Shortcuts),
    ("f", Chord::Action(|| Box::new(crate::panes::file::FormatSelection))),
    ("\\", Chord::Action(|| Box::new(actions::SplitDown))),
    // The line comment (Ctrl / shows the keys).
    ("c", Chord::Action(|| Box::new(crate::panes::file::ToggleLineComment))),
];

/// The chord after Ctrl K that `stroke` finishes, if any.
fn chord(stroke: &Keystroke) -> Option<Chord> {
    let modifiers = &stroke.modifiers;
    if !(modifiers.control || modifiers.platform) || modifiers.shift || modifiers.alt {
        return None;
    }
    CHORDS.iter().find(|(key, _)| *key == stroke.key).map(|(_, chord)| *chord)
}

/// "Ctrl K Ctrl F" ("⌘ K ⌘ F" on macOS): how menus print a chord's keys.
fn chord_name(key: &str) -> SharedString {
    let secondary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    actions::keys_name(&format!("{secondary}-k {secondary}-{key}"))
}

/// The keys menus print for `action`: its Ctrl K chord, else its binding
/// ("Ctrl Shift B"). None when it has neither.
pub fn keys_for(action: &dyn Action, cx: &App) -> Option<SharedString> {
    if let Some((key, _)) = CHORDS.iter().find(|(_, chord)| matches!(chord, Chord::Action(make) if make().partial_eq(action))) {
        return Some(chord_name(key));
    }
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let chips = binding_chips(&keymap, action);
    (!chips.is_empty()).then(|| chips.join(" ").into())
}

/// The keys menus print for `action` with the focus under `contexts`
/// (outermost first): the binding that holds there, as [`keys_for`]
/// prints it ("⌘ C" for the editor's Copy on macOS).
pub fn keys_in(action: &dyn Action, contexts: &[&str], cx: &App) -> Option<SharedString> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let chips = actions::binding_chips_in(&keymap, action, contexts);
    (!chips.is_empty()).then(|| chips.join(" ").into())
}

/// The keys of Settings ▸ Keyboard shortcuts, as menus print them.
pub fn shortcuts_keys() -> SharedString {
    chord_name("s")
}

/// Which list the dropdown opens on: the action that opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    /// Ctrl K.
    All,
    /// Ctrl P: typing a name lists files first anyway.
    Files,
    /// Ctrl Shift P: `>`.
    Commands,
    /// Ctrl Shift O: `@`, the active file's symbols.
    Symbols,
    /// Ctrl T: `@`, the whole project's symbols.
    ProjectSymbols,
    /// `dove::ListBookmarks`: `'`, the project's bookmarks.
    Bookmarks,
}

impl PaletteMode {
    /// The chip it opens with.
    fn prefix(self) -> Option<char> {
        match self {
            PaletteMode::All | PaletteMode::Files => None,
            PaletteMode::Commands => Some('>'),
            PaletteMode::Symbols | PaletteMode::ProjectSymbols => Some('@'),
            PaletteMode::Bookmarks => Some('\''),
        }
    }
}

/// One bookmark row handed to the Command Palette's Bookmarks mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkItem {
    pub path: PathBuf,
    pub display_path: String,
    /// 0-based line number in `path`.
    pub line: usize,
    pub preview: Option<String>,
}

/// Emitted once each time the dropdown closes, whatever closed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteEvent {
    Dismissed,
}

/// What the workspace hands the dropdown when it opens.
pub struct PaletteContext {
    /// "pwsh in ~/code/dove": the New terminal command's detail.
    pub shell: String,
    /// The nest overview is on (its command is listed).
    pub nest: bool,
    /// A project is open (else what needs one is listed disabled).
    pub project: bool,
    pub project_name: SharedString,
    /// The active file's language server, for `@`.
    pub symbol_doc: Option<Rc<LspDocument>>,
    pub files: Arc<Vec<String>>,
    pub trigrams: Option<crate::project::trigram::TrigramSnapshot>,
    pub root: PathBuf,
    /// The files you had in front, the latest first.
    pub recent: Vec<PathBuf>,
    /// Files git doesn't know yet (relative, `/`): "· new".
    pub new_files: HashSet<String>,
    /// The branch checked out, for "on <branch>".
    pub branch: Option<SharedString>,
    /// The file in front, for Run tests to name (and run) its package.
    pub active: Option<PathBuf>,
    /// Bookmarks in this project, for `dove::ListBookmarks` and `'` prefix.
    pub bookmarks: Vec<BookmarkItem>,
}

/// What the query is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Nothing typed.
    Home,
    /// A word or two: find it.
    Name,
    /// Several words: a task to start.
    Sentence,
    /// `?`: the first characters that narrow it down.
    Help,
    /// `>`.
    Commands,
    /// `:`: a line to go to.
    Line,
    /// `@`, in this file.
    FileSymbols,
    /// `@`, in the whole project.
    ProjectSymbols,
    /// `#`: tasks, flows and runs.
    Tasks,
    /// `'`: project bookmarks.
    Bookmarks,
}

/// What `query` is asking for (`@` as this file's symbols).
fn kind_of(query: &str) -> Kind {
    let query = query.trim_start();
    match query.chars().next() {
        Some('?') => Kind::Help,
        Some('>') => Kind::Commands,
        Some(':') => Kind::Line,
        Some('@') => Kind::FileSymbols,
        Some('#') => Kind::Tasks,
        Some('\'') => Kind::Bookmarks,
        _ if query.trim().is_empty() => Kind::Home,
        _ if is_sentence(query) => Kind::Sentence,
        _ => Kind::Name,
    }
}

/// What follows a prefixed query's first character.
fn rest(query: &str) -> &str {
    let query = query.trim_start();
    query[query.chars().next().map_or(0, char::len_utf8)..].trim()
}

/// Whether `text` reads as something to do rather than a name to find:
/// three or more words, most of them plain words (not paths or symbols).
fn is_sentence(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 3 {
        return false;
    }
    let plain =
        words.iter().filter(|word| word.chars().all(|c| c.is_alphabetic() || matches!(c, '\'' | ',' | '.' | '?' | '!' | '-'))).count();
    plain * 3 >= words.len() * 2
}

/// Whether every word of `query` is in one of `files`' paths (ASCII case
/// ignored): "palette more rs" names `src/palette/more.rs`, so it is a
/// file to find, not a task to start.
fn names_a_file(query: &str, files: &[String]) -> bool {
    let words: Vec<&str> = query.split_whitespace().collect();
    !words.is_empty()
        && files
            .iter()
            .any(|file| words.iter().all(|word| file.as_bytes().windows(word.len()).any(|part| part.eq_ignore_ascii_case(word.as_bytes()))))
}

/// [`kind_of`] in the field as opened: in the file finder (`finder`), or
/// when they name one of `files`, words are a name to find, never a task
/// to start.
fn kind_in(query: &str, finder: bool, files: &[String]) -> Kind {
    match kind_of(query) {
        Kind::Sentence if finder || names_a_file(query, files) => Kind::Name,
        kind => kind,
    }
}

/// The files a name finds, by their name and by their text (a row kept
/// for those when there are): [`PER_GROUP`] in all, or every one up to
/// [`PREFIX_ROWS`] in the file finder (`finder`).
fn files_found<'a>(
    query: &str,
    files: &'a [String],
    contents: Vec<&'a (String, String)>,
    finder: bool,
) -> (Vec<&'a str>, Vec<&'a (String, String)>) {
    let rows = if finder { PREFIX_ROWS } else { PER_GROUP };
    let by_name = if contents.is_empty() { rows } else { rows - 1 };
    let named: Vec<&str> =
        fuzzy::rank_scored(query, files.iter().map(String::as_str), true, by_name).iter().map(|hit| files[hit.ix].as_str()).collect();
    let by_text = contents.into_iter().filter(|(file, _)| !named.contains(&file.as_str())).take(rows - named.len()).collect();
    (named, by_text)
}

/// The words of a sentence worth looking for: four letters or more, and
/// not the commonest.
fn keywords(text: &str) -> Vec<String> {
    const COMMON: [&str; 16] = [
        "make", "that", "this", "with", "from", "their", "them", "they", "have", "when", "what", "into", "about", "should", "would",
        "could",
    ];
    let mut words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| word.chars().count() >= 4)
        .map(str::to_lowercase)
        .filter(|word| !COMMON.contains(&word.as_str()))
        .collect();
    words.dedup();
    words
}

/// What a row does.
#[derive(Clone)]
enum Run {
    Command(usize),
    /// Run tests (command `.0`) of one package: project key and package.
    PackageTests(usize, String, String),
    /// A file, relative to the root with `/`.
    File(String),
    Symbol(usize),
    Task(Entity<AgentSession>),
    /// Allow a task's request.
    Allow(Entity<AgentSession>, Arc<str>),
    /// Ask AI about the query: in the chat you're in, else a new task.
    Ask,
    /// Start a task with the query.
    Start,
    /// Narrow it down with this first character (none: everything).
    Prefix(Option<char>),
    /// A file's line and column (1-based).
    Line(PathBuf, u32, u32),
    /// A flow: its editor (the Default team: its roles in Settings).
    Flow(crate::pages::flows::data::FlowRef),
    /// A past task (its chat id), reopened on the board.
    Past(Arc<str>),
    /// One of a flow's runs.
    Record(dove_flow::FlowId, String),
    /// Search inside the project's files.
    SearchText(String),
    /// Ask AI where something like the query lives, the answer in the box.
    AskHere,
    /// `?`'s "Tab · Ask AI instead": with the box empty, the box asks AI
    /// whatever is typed next (Enter); with text, asks it now.
    AskAi,
    /// Put this name in the box ("Did you mean").
    Suggest(String),
    /// Spawn a declarative task from `tasks.jsonc` / `.dove/tasks.jsonc` by label.
    DeclarativeTask(String),
}

/// A row's mark.
#[derive(Clone)]
enum Glyph {
    Icon(IconName, f32, Ink),
    Role(Role),
    File(String),
    /// A key or prefix, as typed (`?`'s rows).
    Key(SharedString),
    /// A symbol's kind in two letters.
    Badge(&'static str, Badge),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink {
    Secondary,
    Ai,
    Accent,
    Done,
    Flow,
    Bad,
    Needs,
}

impl Ink {
    fn color(self, t: &Tokens) -> Hsla {
        match self {
            Ink::Secondary => t.text_secondary,
            Ink::Ai => t.purple,
            Ink::Accent => t.blue,
            Ink::Done => t.green,
            Ink::Flow => t.orange,
            Ink::Bad => t.red,
            Ink::Needs => t.yellow,
        }
    }
}

/// One row.
#[derive(Clone)]
struct Row {
    glyph: Glyph,
    label: SharedString,
    /// Purple: an AI row.
    ai: bool,
    detail: Option<SharedString>,
    keys: Option<SharedString>,
    /// An Allow button on its right.
    allow: Option<(Entity<AgentSession>, Arc<str>)>,
    disabled: bool,
    run: Run,
    /// Where a command belongs ("Agents", "Git"), as a small tag.
    tag: Option<SharedString>,
    /// A name in code (a symbol's), in the code font.
    mono: bool,
    /// A yellow dot: it needs you.
    dot: bool,
}

impl Row {
    fn new(glyph: Glyph, label: impl Into<SharedString>, run: Run) -> Self {
        Row {
            glyph,
            label: label.into(),
            ai: false,
            detail: None,
            keys: None,
            allow: None,
            disabled: false,
            run,
            tag: None,
            mono: false,
            dot: false,
        }
    }
}

enum Entry {
    Section(SharedString),
    Row(Row),
    /// The "Start a task" block.
    Start,
    /// `:`'s lines around the one it goes to (each with its number), that
    /// line, and their language.
    Preview(Vec<(u32, String)>, u32, &'static str),
    /// `:`'s tip: another file, a column.
    LineTip,
    /// `@`'s This file | Whole project, with how many were found.
    Scope(usize),
    /// Nothing is named `.0`; the name likely meant, with how many match it.
    Nothing(SharedString, Option<(SharedString, usize)>),
    /// Still reading the project: files read, of how many.
    Reading(usize, usize),
    /// "More will appear as Dove reads."
    MoreComing,
}

impl Entry {
    fn selectable(&self) -> bool {
        match self {
            Entry::Row(row) => !row.disabled,
            Entry::Start => true,
            _ => false,
        }
    }
}

/// What the model chip opens the model picker as.
const MODEL_CHIP: &str = "ctrl-k-chip-model";

/// A start option chip's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chip {
    Project,
    Branch,
    Mode,
    Model,
}

/// What a started task starts with, as the chips set it.
#[derive(Clone, Debug, PartialEq)]
struct Start {
    /// The open project's index to start it in (None: this one).
    project: Option<(usize, SharedString)>,
    new_branch: bool,
    permission: Permission,
    model: Option<Arc<str>>,
}

pub struct Palette {
    this: WeakEntity<Self>,
    workspace: WeakEntity<Workspace>,
    input: Entity<InputState>,
    open: bool,
    context: Option<PaletteContext>,
    commands: Vec<CommandSpec>,
    command_keys: Vec<String>,
    command_chips: Vec<Option<SharedString>>,
    /// The symbols listed (`@` the file's, else the project's for
    /// `symbols_query`), and what the servers said when they found none.
    symbols: Vec<Symbol>,
    /// What Whole project found declared in the text for `symbols_query`
    /// when no language server finds names.
    declared: Vec<more::Declared>,
    symbols_query: String,
    symbols_note: Option<SharedString>,
    symbols_task: Task<()>,
    /// Files whose text holds `contents_query` (relative, `/`), each with
    /// the word it was found in; set `contents_cancel` stops the search.
    contents: Vec<(String, String)>,
    contents_query: String,
    contents_cancel: Arc<AtomicBool>,
    contents_task: Task<()>,
    /// The package of the file in front, found from the manifests on disk
    /// while the Run view hasn't looked at the project: (file, test project
    /// key, package).
    package: Option<(PathBuf, String, String)>,
    package_task: Task<()>,
    /// Whether the project at the path has tests some runner serves, as
    /// last found (kept between openings, so a project without them never
    /// offers Run tests even for a moment once it was looked at).
    has_tests: Option<(PathBuf, bool)>,
    tests_task: Task<()>,
    /// `:`'s file read from disk (not open in an editor), read once per
    /// opening.
    line_disk: std::cell::RefCell<Option<(PathBuf, gpui_kit::component::input::Rope)>>,
    entries: Vec<Entry>,
    /// Entry index of each selectable row.
    selectable: Vec<usize>,
    selected: usize,
    scroll: ScrollHandle,
    start: Start,
    chip: Option<Chip>,
    /// The open chip menu's row the keys are on; `None`: its chosen one.
    chip_at: Option<usize>,
    /// Where the open chip menu was drawn: it hangs below the palette, and
    /// a press on it is no press outside.
    chip_menu_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// What was typed when a press outside closed the palette: Ctrl K opens
    /// on it again.
    draft: Option<String>,
    restore_focus: Option<FocusHandle>,
    /// The first character that narrows the list, shown as a chip before
    /// the box's text (which leaves it out).
    prefix: Option<char>,
    /// `@` lists the whole project's symbols (else this file's).
    whole_project: bool,
    /// Opened as the file finder (Ctrl P): every file that matches, and
    /// typed words are never a task to start.
    files: bool,
    /// "Ask AI instead" was picked: Enter asks AI what the box says.
    asking: bool,
    /// AI's short answer (Tab), while the box says what it answers.
    answer: Option<Answer>,
    /// The flows and their runs, for `#`, and the project's past tasks
    /// (read off the UI thread).
    lists: Option<Lists>,
    past_task: Task<()>,
    /// Refreshes what was found while the project is still being read.
    reading_task: Option<Task<()>>,
    /// Incremented each time the palette opens so its entrance plays once.
    open_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let this = cx.weak_entity();
        let subscriptions = vec![
            cx.subscribe_in(&input, window, Self::on_input_event),
            // The chords after Ctrl K ([`CHORDS`]), before any key binding
            // sees the key: Cmd C (Ctrl C off macOS) is the field's Copy,
            // Cmd S is Save, Cmd F is Find.
            cx.intercept_keystrokes(move |event, window, cx| {
                let Some(chord) = chord(&event.keystroke) else { return };
                let _ = this.update(cx, |palette, cx| {
                    if palette.open && palette.query(cx).is_empty() && palette.input.read(cx).focus_handle(cx).is_focused(window) {
                        cx.stop_propagation();
                        palette.chord(chord, window, cx);
                    }
                });
            }),
        ];
        Self {
            this: cx.weak_entity(),
            workspace,
            input,
            open: false,
            context: None,
            commands: Vec::new(),
            command_keys: Vec::new(),
            command_chips: Vec::new(),
            symbols: Vec::new(),
            declared: Vec::new(),
            symbols_query: String::new(),
            symbols_note: None,
            symbols_task: Task::ready(()),
            contents: Vec::new(),
            contents_query: String::new(),
            contents_cancel: Arc::default(),
            contents_task: Task::ready(()),
            package: None,
            package_task: Task::ready(()),
            has_tests: None,
            tests_task: Task::ready(()),
            line_disk: Default::default(),
            entries: Vec::new(),
            selectable: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            start: Start { project: None, new_branch: true, permission: Permission::Ask, model: None },
            chip: None,
            chip_at: None,
            chip_menu_bounds: Rc::default(),
            draft: None,
            restore_focus: None,
            prefix: None,
            asking: false,
            whole_project: false,
            files: false,
            answer: None,
            lists: None,
            past_task: Task::ready(()),
            reading_task: None,
            open_generation: 0,
            _subscriptions: subscriptions,
        }
    }

    /// Open on `mode`'s list with `context`, or start over when open.
    pub fn open(&mut self, mode: PaletteMode, context: PaletteContext, window: &mut Window, cx: &mut Context<Self>) {
        self.commands = actions::commands(&context.shell, &active_theme(cx), context.nest, context.project);
        self.command_keys = self.commands.iter().map(command_key).collect();
        self.command_chips = self.commands.iter().map(|command| keys_for(command.action.as_ref(), cx)).collect();
        self.context = Some(context);
        self.line_disk.take();
        self.find_package(cx);
        self.find_tests(cx);
        self.start = Start { project: None, new_branch: true, permission: tasks::default_permission(cx), model: tasks::default_model(cx) };
        self.chip = None;
        self.symbols.clear();
        self.declared.clear();
        self.symbols_query.clear();
        self.symbols_note = None;
        self.stop_contents();
        self.prefix = mode.prefix();
        self.asking = false;
        self.whole_project = mode == PaletteMode::ProjectSymbols;
        self.files = mode == PaletteMode::Files;
        self.answer = None;
        self.lists = None;
        self.past_task = Task::ready(());
        self.reading_task = None;
        // A press outside closed it on a prompt: Ctrl K brings it back.
        let draft = if mode == PaletteMode::All { self.draft.take() } else { None };
        self.input.update(cx, |input, cx| {
            input.set_value(draft.unwrap_or_default(), window, cx);
            input.set_placeholder("", window, cx);
        });
        if !self.open {
            self.open = true;
            self.open_generation = self.open_generation.wrapping_add(1);
            self.restore_focus = window.focused(cx);
        }
        self.query_changed(cx);
        self.input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// A press outside closed it: what was typed waits for the next Ctrl K.
    fn close_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).value().to_string();
        self.draft = (self.prefix.is_none() && !typed.trim().is_empty()).then_some(typed);
        self.close(window, cx);
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Close and give focus back to where it was. Emits
    /// [`PaletteEvent::Dismissed`].
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.chip = None;
        if crate::ai::picker::is_open(MODEL_CHIP, cx) {
            crate::ai::picker::close(false, cx);
        }
        self.symbols_task = Task::ready(());
        self.reading_task = None;
        self.stop_contents();
        crate::theme::cancel_preview(cx);
        match self.restore_focus.take() {
            Some(focus) => focus.focus(window, cx),
            None => window.blur(cx),
        }
        cx.emit(PaletteEvent::Dismissed);
        cx.notify();
    }

    /// The field's input, for the top bar while open, after the chip of
    /// the first character that narrows the list. It carries the
    /// dropdown's keys: ↑/↓ move, Enter runs (Ctrl Enter beside, or starts
    /// and opens; Shift Enter opens a symbol to the side), Tab asks AI,
    /// Backspace in an empty box drops the chip, Esc closes, and the chords
    /// right after Ctrl K ([`CHORDS`]) run theirs.
    pub fn input_element(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let (up, down, tab, escape, keys) = (self.this.clone(), self.this.clone(), self.this.clone(), self.this.clone(), self.this.clone());
        div()
            .id("dove-ctrl-k-input")
            .key_context(KEY_CONTEXT)
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_1()
            .min_w_0()
            .capture_action(move |_: &MoveUp, window, cx| {
                cx.stop_propagation();
                let _ = up.update(cx, |palette, cx| {
                    if !palette.move_in_chip(-1, window, cx) {
                        palette.select_by(-1, cx);
                    }
                });
            })
            .capture_action(move |_: &MoveDown, window, cx| {
                cx.stop_propagation();
                let _ = down.update(cx, |palette, cx| {
                    if !palette.move_in_chip(1, window, cx) {
                        palette.select_by(1, cx);
                    }
                });
            })
            .capture_action(move |_: &IndentInline, window, cx| {
                cx.stop_propagation();
                let _ = tab.update(cx, |palette, cx| palette.tab(window, cx));
            })
            .capture_key_down(move |event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                let modifiers = &stroke.modifiers;
                let plain = !(modifiers.control || modifiers.platform || modifiers.alt);
                if plain && !modifiers.shift && stroke.key == "backspace" {
                    let _ = keys.update(cx, |palette, cx| {
                        if palette.prefix.is_some() && palette.input.read(cx).value().is_empty() {
                            cx.stop_propagation();
                            palette.set_prefix(None, window, cx);
                        }
                    });
                    return;
                }
                if plain && modifiers.shift && stroke.key == "enter" {
                    let _ = keys.update(cx, |palette, cx| {
                        if matches!(palette.kind(&palette.query(cx)), Kind::FileSymbols | Kind::ProjectSymbols) {
                            cx.stop_propagation();
                            palette.confirm(true, window, cx);
                        }
                    });
                }
            })
            .on_action(move |_: &Escape, window, cx| {
                let _ = escape.update(cx, |palette, cx| {
                    if palette.chip.take().is_some() {
                        cx.notify();
                    } else {
                        palette.close(window, cx);
                    }
                });
            })
            .when_some(self.prefix, |this, prefix| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(16.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(with_alpha(t.blue, 0x38))
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.blue)
                        .child(prefix.to_string()),
                )
            })
            // The field's padding is the bar's: none of the input's own.
            .child(div().flex_1().min_w_0().child(
                Input::new(&self.input).aria_label("Search files, run a command, or ask AI").appearance(false).px_0().text_size(px(12.5)),
            ))
            .into_any_element()
    }

    /// What the box asks: its chip's character, then its text.
    fn query(&self, cx: &App) -> String {
        let value = self.input.read(cx).value();
        match self.prefix {
            Some(prefix) => format!("{prefix}{value}"),
            None => value.to_string(),
        }
    }

    /// Narrow the list with `prefix` (none: everything), the box emptied.
    fn set_prefix(&mut self, prefix: Option<char>, window: &mut Window, cx: &mut Context<Self>) {
        self.prefix = prefix;
        if prefix == Some('@') {
            self.whole_project = self.context.as_ref().is_none_or(|context| context.symbol_doc.is_none());
        }
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.input.read(cx).focus_handle(cx).focus(window, cx);
        self.query_changed(cx);
        cx.notify();
    }

    fn on_input_event(&mut self, _: &Entity<InputState>, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                // A first character that narrows the list becomes the chip.
                let value = self.input.read(cx).value().to_string();
                if self.prefix.is_none()
                    && let Some(prefix) = value.chars().next().filter(|first| more::PREFIXES.contains(first))
                {
                    if prefix == '@' {
                        self.whole_project = self.context.as_ref().is_none_or(|context| context.symbol_doc.is_none());
                    }
                    self.prefix = Some(prefix);
                    self.asking = false;
                    self.input.update(cx, |input, cx| input.set_placeholder("", window, cx));
                    let rest = value[prefix.len_utf8()..].trim_start().to_string();
                    self.input.update(cx, |input, cx| input.set_value(rest, window, cx));
                }
                self.chip = None;
                self.query_changed(cx);
                cx.notify();
            }
            InputEvent::PressEnter { secondary, .. } => self.confirm(*secondary, window, cx),
            _ => {}
        }
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if !self.answer_shown(&query) {
            self.answer = None;
        }
        match self.kind(&query) {
            Kind::FileSymbols => self.load_file_symbols(cx),
            Kind::ProjectSymbols => self.load_project_symbols(rest(&query).to_string(), cx),
            Kind::Name => {
                self.load_project_symbols(query.trim().to_string(), cx);
                self.load_contents(query.trim().to_string(), cx);
                self.watch_reading(cx);
            }
            Kind::Sentence => {
                let words = keywords(&query);
                self.load_project_symbols(words.first().cloned().unwrap_or_default(), cx);
            }
            Kind::Tasks => {
                if self.lists.is_none() {
                    let live: HashSet<String> = crate::flow_runs::live_runs(cx).into_keys().collect();
                    let root = self.context.as_ref().map(|context| context.root.clone()).filter(|root| !root.as_os_str().is_empty());
                    self.lists = Some(more::flows_and_runs(root.as_deref(), &live));
                    self.read_past(root, cx);
                }
                self.symbols_task = Task::ready(());
            }
            Kind::Home | Kind::Help | Kind::Commands | Kind::Line | Kind::Bookmarks => {
                self.symbols_task = Task::ready(());
            }
        }
        self.rebuild(cx);
        self.sync_theme_preview(cx);
    }

    /// Preview a theme live while a `SelectTheme` command row is highlighted in
    /// the palette, reverting automatically when another row is selected or the
    /// palette is dismissed.
    fn sync_theme_preview(&self, cx: &mut App) {
        let preview_id = self
            .selectable
            .get(self.selected)
            .and_then(|ix| self.entries.get(*ix))
            .and_then(|entry| match entry {
                Entry::Row(row) => match row.run {
                    Run::Command(cmd_ix) => {
                        self.commands.get(cmd_ix).and_then(|cmd| cmd.action.as_any().downcast_ref::<actions::SelectTheme>())
                    }
                    _ => None,
                },
                _ => None,
            })
            .map(|select| select.0.clone());
        match preview_id {
            Some(id) => crate::theme::set_preview_by_id(id.as_ref(), cx),
            None => crate::theme::cancel_preview(cx),
        }
    }

    /// While the project is still being read, list what was found so far
    /// again as more comes, keeping the row chosen.
    fn watch_reading(&mut self, cx: &mut Context<Self>) {
        if self.reading_task.is_some() || self.reading(cx).is_none() {
            return;
        }
        self.reading_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(READING_TICK).await;
                let more = this
                    .update(cx, |this, cx| {
                        if !this.open {
                            return false;
                        }
                        let selected = this.selected;
                        this.rebuild(cx);
                        this.selected = selected.min(this.selectable.len().saturating_sub(1));
                        cx.notify();
                        this.reading(cx).is_some()
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        }));
    }

    fn load_file_symbols(&mut self, cx: &mut Context<Self>) {
        if self.symbols_query == "@" {
            return;
        }
        self.symbols.clear();
        self.declared.clear();
        self.symbols_query = "@".into();
        let Some(doc) = self.context.as_ref().and_then(|context| context.symbol_doc.clone()) else {
            self.symbols_note = Some("Open a file with a language server to list its symbols".into());
            return;
        };
        if !doc.has_symbols(cx) {
            let Some(server) = doc.server_name(cx) else {
                self.symbols_note = Some("This file has no language server: Whole project finds names".into());
                return;
            };
            self.symbols_note = Some(
                if doc.missing(cx).is_some() {
                    format!("{server} isn't installed: Whole project finds names meanwhile")
                } else if !doc.is_running(cx) {
                    // Asked again as you type, until it is up.
                    self.symbols_query.clear();
                    format!("{server} is still starting: Whole project finds names meanwhile")
                } else {
                    format!("{server} doesn't list this file's symbols")
                }
                .into(),
            );
            return;
        }
        self.symbols_note = Some("Asking the language server…".into());
        let symbols = doc.symbols(cx);
        self.symbols_task = cx.spawn(async move |this, cx| {
            let symbols = symbols.await;
            let _ = this.update(cx, |this, cx| this.symbols_loaded(symbols, "@".into(), cx));
        });
    }

    /// Read the project's past tasks for `#`, off the UI thread.
    fn read_past(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(root) = root else { return };
        let read = cx.background_spawn(async move { crate::pages::agents::read_past(&root) });
        self.past_task = cx.spawn(async move |this, cx| {
            let past = read.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(lists) = &mut this.lists {
                    lists.past = past;
                    this.rebuild(cx);
                    cx.notify();
                }
            });
        });
    }

    fn load_project_symbols(&mut self, query: String, cx: &mut Context<Self>) {
        if query.is_empty() {
            self.symbols.clear();
            self.declared.clear();
            self.symbols_query.clear();
            self.symbols_note = Some("Type a name to find it in the project".into());
            return;
        }
        if query == self.symbols_query {
            return;
        }
        let Some((root, files, trigrams)) =
            self.context.as_ref().map(|context| (context.root.clone(), context.files.clone(), context.trigrams.clone()))
        else {
            return;
        };
        self.symbols_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SYMBOL_DEBOUNCE).await;
            let Ok(request) = this.update(cx, |_, cx| lsp::project_symbols(&root, &query, cx)) else {
                return;
            };
            if let Some(request) = request {
                let symbols = request.await;
                let _ = this.update(cx, |this, cx| this.symbols_loaded(symbols, query, cx));
                return;
            }
            // No server finds names: the project's text, where it declares them.
            let declared = match more::declaration_plan(&query) {
                Some(plan) => cx
                    .background_executor()
                    .spawn(async move { more::declarations_indexed(&root, &files, &plan, trigrams.as_ref(), PREFIX_ROWS, &Arc::default()) })
                    .await,
                None => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| this.declared_loaded(declared, query, cx));
        });
    }

    fn declared_loaded(&mut self, declared: Vec<more::Declared>, query: String, cx: &mut Context<Self>) {
        self.symbols_note = declared.is_empty().then(|| "No symbols match".into());
        self.symbols.clear();
        self.declared = declared;
        self.symbols_query = query;
        self.rebuild_keeping(cx);
        cx.notify();
    }

    fn symbols_loaded(&mut self, symbols: anyhow::Result<Vec<Symbol>>, query: String, cx: &mut Context<Self>) {
        self.symbols_note = match &symbols {
            Err(err) => Some(lsp::error_text(err).into()),
            Ok(symbols) if symbols.is_empty() => Some("No symbols match".into()),
            Ok(_) => None,
        };
        self.symbols = symbols.unwrap_or_default();
        self.declared.clear();
        self.symbols_query = query;
        self.rebuild_keeping(cx);
        cx.notify();
    }

    /// Look for `query` in the text of the project's files once typing
    /// pauses: the Files group's rows found by what they say.
    fn load_contents(&mut self, query: String, cx: &mut Context<Self>) {
        if query == self.contents_query {
            return;
        }
        self.stop_contents();
        self.contents_query = query.clone();
        let Some(context) = self.context.as_ref() else { return };
        let Ok(Some(plan)) = find::SearchPlan::for_query(&query, find::Options::default()) else { return };
        let (root, files, trigrams, cancel) =
            (context.root.clone(), context.files.clone(), context.trigrams.clone(), self.contents_cancel.clone());
        self.contents_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SYMBOL_DEBOUNCE).await;
            let found = cx
                .background_executor()
                .spawn(async move { text_matches_indexed(&root, &files, &plan, trigrams.as_ref(), PER_GROUP, &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.contents_query == query {
                    this.contents = found;
                    this.rebuild_keeping(cx);
                    cx.notify();
                }
            });
        });
    }

    /// Drop what the last text search found, and stop it if it still runs.
    fn stop_contents(&mut self) {
        self.contents_cancel.store(true, Ordering::Relaxed);
        self.contents_cancel = Arc::default();
        self.contents_task = Task::ready(());
        self.contents.clear();
        self.contents_query.clear();
    }

    /// Find whether the project has tests some runner serves: without them,
    /// Run tests and Rerun failed tests are offered nowhere (an empty
    /// project has nothing to run).
    fn find_tests(&mut self, cx: &mut Context<Self>) {
        let Some(context) = self.context.as_ref().filter(|context| context.project) else { return };
        let root = context.root.clone();
        if let Some((known, false)) = &self.has_tests
            && *known == root
        {
            actions::no_tests(&mut self.commands);
        }
        let custom = test_panes::store::custom_config(&root);
        self.tests_task = cx.spawn(async move |this, cx| {
            let found = {
                let root = root.clone();
                cx.background_executor().spawn(async move { !dove_tests::detect(&root, custom.as_ref()).is_empty() }).await
            };
            let _ = this.update(cx, |this, cx| {
                let was = this.has_tests.replace((root.clone(), found));
                if this.context.as_ref().is_none_or(|context| context.root != root) || was == Some((root, found)) {
                    return;
                }
                if found {
                    // Tests came since: back as they were.
                    for command in &mut this.commands {
                        if command.unavailable.as_deref() == Some(actions::NO_TESTS) {
                            command.unavailable = None;
                        }
                    }
                } else {
                    actions::no_tests(&mut this.commands);
                }
                this.rebuild_keeping(cx);
                cx.notify();
            });
        });
    }

    /// Find the package of the file in front (Run tests · dove-git) when the
    /// test store doesn't know the project yet.
    fn find_package(&mut self, cx: &mut Context<Self>) {
        let Some(context) = self.context.as_ref() else { return };
        let Some(file) = context.active.clone() else { return };
        if self.package.as_ref().is_some_and(|(known, ..)| *known == file)
            || test_panes::store::read_store(cx).and_then(|store| store.package_of(&file)).is_some()
        {
            return;
        }
        let root = context.root.clone();
        let custom = test_panes::store::custom_config(&root);
        self.package_task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { package_in(&root, custom.as_ref(), &file).map(|(key, package)| (file, key, package)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if found.is_some() {
                    this.package = found;
                    this.rebuild_keeping(cx);
                    cx.notify();
                }
            });
        });
    }

    // The lists.

    /// [`Self::rebuild`] for results that came in on their own (symbols,
    /// text matches): the row chosen stays chosen where it is still listed.
    fn rebuild_keeping(&mut self, cx: &App) {
        let key = |palette: &Self, ix: usize| match palette.entries.get(ix) {
            Some(Entry::Row(row)) => Some((row.label.clone(), row.detail.clone())),
            _ => None,
        };
        let chosen = self.selectable.get(self.selected).and_then(|ix| key(self, *ix));
        self.rebuild(cx);
        let keys: Vec<_> = self.selectable.iter().map(|ix| key(self, *ix)).collect();
        if let Some(at) = kept_at(&keys, chosen.as_ref()) {
            self.selected = at;
            self.scroll.scroll_to_item(self.selectable[at]);
        }
    }

    fn rebuild(&mut self, cx: &App) {
        let query = self.query(cx);
        let kind = self.kind(&query);
        let reading = if kind == Kind::Name { self.reading(cx) } else { None };
        // The files as the project has them: so far while it is read, then
        // the finished list (it comes when the walk ends).
        if let (Some(context), Some(deps)) = (self.context.as_mut(), cx.try_global::<crate::panes::PaneDeps>()) {
            let files = deps.project.read(cx).files();
            if !Arc::ptr_eq(&context.files, files) {
                context.files = files.clone();
            }
        }
        let entries = if self.answer_shown(&query) {
            Vec::new()
        } else if self.asking && self.prefix.is_none() {
            more::asking_list(query.trim())
        } else {
            match kind {
                Kind::Home => self.home(cx),
                Kind::Name => match reading {
                    Some((read, total)) => self.found_so_far(query.trim(), read, total),
                    None => self.found(query.trim(), cx),
                },
                Kind::Sentence => self.sentence(query.trim(), cx),
                Kind::Help => self.help_list(),
                Kind::Commands => self.commands_list(rest(&query)),
                Kind::Line => self.line_list(rest(&query), cx),
                Kind::FileSymbols | Kind::ProjectSymbols => self.symbols_list(rest(&query)),
                Kind::Tasks => self.tasks_list(rest(&query), cx),
                Kind::Bookmarks => self.bookmarks_list(rest(&query)),
            }
        };
        self.selectable = entries.iter().enumerate().filter(|(_, entry)| entry.selectable()).map(|(ix, _)| ix).collect();
        // A name starts on the best match, not on Ask AI (Tab asks).
        let asks_first = matches!(entries.first(), Some(Entry::Row(row)) if matches!(row.run, Run::Ask));
        self.selected = if kind == Kind::Name && asks_first && self.selectable.len() > 1 { 1 } else { 0 };
        self.entries = entries;
        self.scroll.scroll_to_item(0);
    }

    fn file_row(&self, relative: &str, extra: Option<String>) -> Row {
        let (name, dir) = match relative.rsplit_once('/') {
            Some((dir, name)) => (name.to_string(), Some(short_dir(dir).to_string())),
            None => (relative.to_string(), None),
        };
        let new = self.context.as_ref().is_some_and(|context| context.new_files.contains(relative));
        let detail = [dir, new.then(|| "new".to_string()), extra].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        Row {
            glyph: Glyph::File(name.clone()),
            label: name.into(),
            ai: false,
            detail: (!detail.is_empty()).then(|| detail.into()),
            keys: None,
            allow: None,
            disabled: false,
            run: Run::File(relative.to_string()),
            tag: None,
            mono: false,
            dot: false,
        }
    }

    fn task_row(task: &TaskSummary, detail: String) -> Row {
        Row {
            glyph: Glyph::Icon(IconName::Sparkles, 13., Ink::Ai),
            label: task.title.clone(),
            ai: false,
            detail: Some(detail.into()),
            keys: None,
            allow: None,
            disabled: false,
            run: Run::Task(task.session.clone()),
            tag: None,
            mono: false,
            dot: false,
        }
    }

    fn command_row(&self, ix: usize) -> Row {
        let command = &self.commands[ix];
        let disabled = command.unavailable.is_some();
        Row {
            glyph: Glyph::Icon(command.icon, 15., Ink::Secondary),
            label: command.label.clone(),
            ai: false,
            detail: command.unavailable.clone().or_else(|| command.detail.clone()),
            keys: if disabled { None } else { self.command_chips.get(ix).cloned().flatten() },
            allow: None,
            disabled,
            run: Run::Command(ix),
            tag: None,
            mono: false,
            dot: false,
        }
    }

    fn symbol_row(&self, ix: usize) -> Row {
        let symbol = &self.symbols[ix];
        let root = self.context.as_ref().map(|context| context.root.as_path());
        Row {
            glyph: Glyph::Icon(IconName::Braces, 12., Ink::Secondary),
            label: symbol.name.clone().into(),
            ai: false,
            detail: Some(symbol_detail(symbol, root).into()),
            keys: None,
            allow: None,
            disabled: false,
            run: Run::Symbol(ix),
            tag: None,
            mono: false,
            dot: false,
        }
    }

    /// Just opened: what needs you, where you were, what you run often.
    fn home(&self, cx: &App) -> Vec<Entry> {
        let mut entries = Vec::new();
        let tasks = tasks::tasks(cx);
        let needs: Vec<&TaskSummary> = tasks.iter().filter(|task| task.request.is_some()).collect();
        if !needs.is_empty() {
            entries.push(Entry::Section("Needs you".into()));
            for task in needs {
                let Some(request) = &task.request else { continue };
                let role = task.agents.iter().find(|agent| agent.activity.as_ref() == "needs you").map_or(Role::Ai, |agent| agent.role);
                entries.push(Entry::Row(Row {
                    glyph: Glyph::Role(role),
                    label: request.paused().unwrap_or_else(|| request_label(role, request)).into(),
                    ai: false,
                    detail: Some(task.title.clone()),
                    keys: None,
                    // A pause is no permission: its row opens the task.
                    // Allow beside a command only when the row names all of it.
                    allow: (request.waits == tasks::Waits::Permission && tasks::fits_a_line(request))
                        .then(|| (task.session.clone(), request.id.clone())),
                    disabled: false,
                    run: Run::Task(task.session.clone()),
                    tag: None,
                    mono: false,
                    dot: false,
                }));
            }
        }
        // Files you had in front and tasks by their latest activity.
        let mut recent: Vec<Entry> = Vec::new();
        if let Some(context) = &self.context {
            let files: Vec<String> = context.recent.iter().filter_map(|path| relative(&context.root, path)).take(RECENT_ROWS).collect();
            let mut tasks_seen = tasks.iter().filter(|task| task.column != Column::Done).take(1).map(|task| {
                let (done, all) = task.progress();
                let detail = if all > 0 { format!("task · {done} of {all} steps") } else { "task".to_string() };
                Entry::Row(Self::task_row(task, detail))
            });
            for (ix, file) in files.iter().enumerate() {
                recent.push(Entry::Row(self.file_row(file, None)));
                // The task you were on sits after the file you were in.
                if ix == 0
                    && let Some(task) = tasks_seen.next()
                {
                    recent.push(task);
                }
            }
            recent.extend(tasks_seen);
            recent.truncate(RECENT_ROWS);
        }
        if !recent.is_empty() {
            entries.push(Entry::Section("Where you were".into()));
            entries.extend(recent);
        }
        let often = often(&self.commands);
        if !often.is_empty() {
            entries.push(Entry::Section("Often".into()));
            for ix in often.into_iter().take(OFTEN_ROWS) {
                entries.push(Entry::Row(self.often_row(ix, cx)));
            }
        }
        entries
    }

    /// An Often row. Run tests names the package of the file in front, and
    /// runs just that package's tests.
    fn often_row(&self, ix: usize, cx: &App) -> Row {
        let mut row = self.command_row(ix);
        if !row.disabled
            && self.commands[ix].action.name() == actions::TestProject.name()
            && let Some((key, package)) = self.active_package(cx)
        {
            row.detail = Some(package.clone().into());
            row.run = Run::PackageTests(ix, key, package);
        }
        row
    }

    /// The test project (its key) and package the file in front is in: the
    /// test store's, else what the manifests said.
    fn active_package(&self, cx: &App) -> Option<(String, String)> {
        let file = self.context.as_ref()?.active.as_deref()?;
        test_panes::store::read_store(cx).and_then(|store| store.package_of(file)).or_else(|| {
            let (known, key, package) = self.package.as_ref()?;
            (known == file).then(|| (key.clone(), package.clone()))
        })
    }

    /// Typing a name: Ask AI, then what matches by kind.
    fn found(&self, query: &str, cx: &App) -> Vec<Entry> {
        let mut entries = vec![Entry::Row(self.ask_row(format!("Ask AI about “{query}”"), cx))];
        if let Some(context) = &self.context {
            let contents: Vec<&(String, String)> = if self.contents_query == query { self.contents.iter().collect() } else { Vec::new() };
            let (named, by_text) = files_found(query, &context.files, contents, self.files);
            if !named.is_empty() || !by_text.is_empty() {
                entries.push(Entry::Section("Files".into()));
                for file in named {
                    entries.push(Entry::Row(self.file_row(file, None)));
                }
                for (file, word) in by_text {
                    entries.push(Entry::Row(self.file_row(file, Some(format!("“{word}”")))));
                }
            }
        }
        if self.symbols_query == query && !self.symbols.is_empty() {
            entries.push(Entry::Section("Symbols".into()));
            entries.extend((0..self.symbols.len()).take(PER_GROUP).map(|ix| Entry::Row(self.symbol_row(ix))));
        }
        let project_root = self.context.as_ref().map(|context| context.root.as_path()).filter(|root| !root.as_os_str().is_empty());
        let declarative_tasks = more::declarative_task_rows(project_root, query, PER_GROUP);
        let tasks: Vec<TaskSummary> = tasks::tasks(cx).into_iter().filter(|task| tasks::matches(task, query, cx)).take(PER_GROUP).collect();
        if !declarative_tasks.is_empty() || !tasks.is_empty() {
            entries.push(Entry::Section("Tasks".into()));
            for row in declarative_tasks {
                entries.push(Entry::Row(row));
            }
            for task in &tasks {
                entries.push(Entry::Row(Self::task_row(task, task_state(task))));
            }
        }
        let ranked = listed_commands(&self.commands, &self.command_keys, query);
        let (settings, others): (Vec<&fuzzy::Hit>, Vec<&fuzzy::Hit>) = ranked
            .iter()
            .filter(|hit| hit.score > 0 && self.commands[hit.ix].unavailable.is_none())
            .partition(|hit| is_setting(&self.commands[hit.ix]));
        if !settings.is_empty() {
            entries.push(Entry::Section("Settings".into()));
            entries.extend(settings.into_iter().take(PER_GROUP).map(|hit| Entry::Row(self.setting_row(hit.ix))));
        }
        if !others.is_empty() {
            entries.push(Entry::Section("Commands".into()));
            entries.extend(others.into_iter().take(PER_GROUP).map(|hit| Entry::Row(self.command_row(hit.ix))));
        }
        // Nothing but Ask AI once the servers answered: what to try instead.
        if entries.len() == 1 && self.symbols_query == query {
            return self.nothing_list(query, cx);
        }
        entries
    }

    fn setting_row(&self, ix: usize) -> Row {
        let mut row = self.command_row(ix);
        row.glyph = Glyph::Icon(IconName::Settings, 19., Ink::Secondary);
        row
    }

    /// The row that asks AI: in the chat you're in, else a new task.
    fn ask_row(&self, label: String, cx: &App) -> Row {
        let detail = agents_panel::shown_task(cx).map(|task| SharedString::from(format!("in {}", task.title)));
        Row {
            glyph: Glyph::Icon(IconName::Sparkles, 13., Ink::Ai),
            label: label.into(),
            ai: true,
            detail: detail.or_else(|| Some("a new task".into())),
            keys: Some("Tab".into()),
            allow: None,
            disabled: false,
            run: Run::Ask,
            tag: None,
            mono: false,
            dot: false,
        }
    }

    /// Typing a sentence: start a task with it, ask in this chat, the
    /// commands that say it, and what might be related.
    fn sentence(&self, query: &str, cx: &App) -> Vec<Entry> {
        let mut entries = vec![Entry::Start];
        if let Some(task) = agents_panel::shown_task(cx) {
            entries.push(Entry::Row(Row {
                glyph: Glyph::Icon(IconName::Sparkles, 13., Ink::Ai),
                label: format!("Ask in {}", task.title).into(),
                ai: true,
                detail: Some("the chat you're in".into()),
                keys: Some("Tab".into()),
                allow: None,
                disabled: false,
                run: Run::Ask,
                tag: None,
                mono: false,
                dot: false,
            }));
        }
        let saying = commands_saying(&self.commands, &self.command_keys, query);
        if !saying.is_empty() {
            entries.push(Entry::Section("Commands".into()));
            entries.extend(saying.into_iter().take(PER_GROUP).map(|ix| Entry::Row(self.command_row(ix))));
        }
        let words = keywords(query);
        let mut related: Vec<Entry> = Vec::new();
        if let Some(context) = &self.context {
            let mut seen = HashSet::new();
            for word in &words {
                for hit in fuzzy::rank_scored(word, context.files.iter().map(String::as_str), true, 1) {
                    if hit.score > 0 && seen.insert(hit.ix) {
                        related.push(Entry::Row(self.file_row(&context.files[hit.ix], None)));
                    }
                }
                if !related.is_empty() {
                    break;
                }
            }
        }
        if words.first().is_some_and(|word| *word == self.symbols_query)
            && let Some(ix) = (0..self.symbols.len()).next()
        {
            related.push(Entry::Row(self.symbol_row(ix)));
        }
        let tasks = tasks::tasks(cx);
        if let Some(task) = tasks.iter().find(|task| words.iter().any(|word| tasks::matches(task, word, cx))) {
            related.push(Entry::Row(Self::task_row(task, task_state(task))));
        }
        if !related.is_empty() {
            entries.push(Entry::Section("Might be related".into()));
            entries.extend(related);
        }
        let _ = query;
        entries
    }

    /// `>`: every command, best match first, each tagged with where it
    /// belongs.
    fn commands_list(&self, query: &str) -> Vec<Entry> {
        listed_commands(&self.commands, &self.command_keys, query)
            .iter()
            .take(PREFIX_ROWS)
            .map(|hit| {
                let command = &self.commands[hit.ix];
                let mut row = self.command_row(hit.ix);
                row.tag = Some(if is_setting(command) { "Settings" } else { command.group.label() }.into());
                Entry::Row(row)
            })
            .collect()
    }

    /// `'`: project bookmarks with `relative_path:line` and line text preview.
    fn bookmarks_list(&self, query: &str) -> Vec<Entry> {
        let Some(context) = &self.context else {
            return Vec::new();
        };
        if context.bookmarks.is_empty() {
            return Vec::new();
        }
        let labels: Vec<String> = context.bookmarks.iter().map(|bm| format!("{}:{}", bm.display_path, bm.line + 1)).collect();
        let search_keys: Vec<String> = context
            .bookmarks
            .iter()
            .zip(&labels)
            .map(|(bm, label)| match &bm.preview {
                Some(preview) => format!("{label} {preview}"),
                None => label.clone(),
            })
            .collect();
        let indices: Vec<usize> = if query.trim().is_empty() {
            (0..context.bookmarks.len()).take(PREFIX_ROWS).collect()
        } else {
            fuzzy::rank_labeled(query, labels.iter().zip(&search_keys).map(|(label, key)| (label.as_str(), key.as_str())), PREFIX_ROWS)
                .into_iter()
                .map(|hit| hit.ix)
                .collect()
        };
        indices
            .into_iter()
            .map(|ix| {
                let bm = &context.bookmarks[ix];
                Entry::Row(Row {
                    glyph: Glyph::Icon(IconName::Bookmark, 14., Ink::Secondary),
                    label: labels[ix].clone().into(),
                    ai: false,
                    detail: bm.preview.clone().map(SharedString::from),
                    keys: None,
                    allow: None,
                    disabled: false,
                    run: Run::Line(bm.path.clone(), bm.line as u32 + 1, 0),
                    tag: None,
                    mono: false,
                    dot: false,
                })
            })
            .collect()
    }

    /// `@`: This file | Whole project, then the symbols, best match first.
    fn symbols_list(&self, query: &str) -> Vec<Entry> {
        let keys: Vec<String> = self
            .symbols
            .iter()
            .map(|symbol| match &symbol.container {
                Some(container) => format!("{} {container}", symbol.name),
                None => symbol.name.clone(),
            })
            .collect();
        let hits = fuzzy::rank_labeled(
            query,
            self.symbols.iter().zip(&keys).map(|(symbol, key)| (symbol.name.as_str(), key.as_str())),
            PREFIX_ROWS,
        );
        let mut listed: Vec<usize> = hits.into_iter().map(|hit| hit.ix).collect();
        // What the servers found for this very query and dove's matching
        // would not have: theirs to judge.
        if self.symbols_query == query {
            let found: HashSet<usize> = listed.iter().copied().collect();
            listed.extend((0..self.symbols.len()).filter(|ix| !found.contains(ix)).take(PREFIX_ROWS.saturating_sub(found.len())));
        }
        // Names the text declares, while no server finds them: best match
        // first, as the servers' would be.
        let declared =
            fuzzy::rank_labeled(query, self.declared.iter().map(|declared| (declared.name.as_str(), declared.name.as_str())), PREFIX_ROWS);
        let mut entries = vec![Entry::Scope(listed.len() + declared.len())];
        entries.extend(listed.into_iter().map(|ix| {
            let symbol = &self.symbols[ix];
            let (letters, badge) = more::badge(symbol.kind_label());
            let mut row = Row::new(Glyph::Badge(letters, badge), symbol.name.clone(), Run::Symbol(ix));
            row.mono = true;
            row.detail = Some(more::symbol_place(symbol).into());
            Entry::Row(row)
        }));
        entries.extend(declared.into_iter().map(|hit| {
            let declared = &self.declared[hit.ix];
            let (letters, badge) = more::badge(declared.kind);
            let mut row = Row::new(
                Glyph::Badge(letters, badge),
                declared.name.clone(),
                Run::Line(declared.path.clone(), declared.line, declared.column),
            );
            row.mono = true;
            let file = declared.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            row.detail = Some(format!("{file}:{}", declared.line).into());
            Entry::Row(row)
        }));
        entries
    }

    // Keys and running.

    fn select_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.open || self.selectable.is_empty() {
            return;
        }
        let count = self.selectable.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(count) as usize;
        let entry = self.selectable[self.selected];
        // Moving up into a group shows its header too.
        let reveal = if entry > 0 && matches!(self.entries.get(entry - 1), Some(Entry::Section(_))) { entry - 1 } else { entry };
        self.scroll.scroll_to_item(reveal);
        self.sync_theme_preview(cx);
        cx.notify();
    }

    /// Tab: ask AI about the query, the answer in the box (a sentence asks
    /// in the chat you're in); in `@`, switch between this file and the
    /// whole project.
    fn tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.query(cx);
        match self.kind(&query) {
            Kind::Sentence if agents_panel::shown_task(cx).is_some() => self.run(Run::Ask, false, window, cx),
            Kind::Name | Kind::Sentence => self.ask_here(None, cx),
            Kind::FileSymbols => self.set_scope(true, cx),
            Kind::ProjectSymbols => self.set_scope(false, cx),
            _ => {}
        }
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A chip's menu is open: Enter picks in it.
        if self.pick_in_chip(window, cx) {
            return;
        }
        // An answer in the box: Enter continues in the chat.
        if self.answer_shown(&self.query(cx)) {
            self.run(Run::Ask, false, window, cx);
            return;
        }
        if self.asking && self.prefix.is_none() {
            self.run(Run::AskAi, false, window, cx);
            return;
        }
        let Some(entry) = self.selectable.get(self.selected).and_then(|ix| self.entries.get(*ix)) else {
            return;
        };
        let run = match entry {
            Entry::Row(row) => row.run.clone(),
            Entry::Start => Run::Start,
            _ => return,
        };
        self.run(run, secondary, window, cx);
    }

    /// Run a chord after Ctrl K: close, so focus is back where Ctrl K was
    /// pressed (the editor, for Format selection), then run it there.
    fn chord(&mut self, chord: Chord, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
        window.defer(cx, move |window, cx| match chord {
            // Settings › Keyboard shortcuts.
            Chord::Shortcuts => window.dispatch_action(Box::new(crate::actions::OpenKeyboardShortcuts), cx),
            Chord::Action(make) => window.dispatch_action(make(), cx),
        });
    }

    /// Run `run` (`secondary`: Ctrl Enter, beside or start and open; in
    /// `>`, change the command's key; in `#`, open the task in Code).
    fn run(&mut self, run: Run, secondary: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Rows that change what the box says keep it open.
        match &run {
            Run::Prefix(prefix) => return self.set_prefix(*prefix, window, cx),
            Run::Suggest(name) => {
                self.prefix = None;
                self.input.update(cx, |input, cx| input.set_value(name.clone(), window, cx));
                self.query_changed(cx);
                cx.notify();
                return;
            }
            Run::AskHere => {
                let query = self.query(cx);
                return self.ask_here(Some(format!("Where in this project is something like “{}”?", query.trim())), cx);
            }
            Run::AskAi => {
                if self.query(cx).trim().is_empty() || self.prefix.is_some() {
                    self.set_prefix(None, window, cx);
                    self.asking = true;
                    self.input.update(cx, |input, cx| input.set_placeholder("Ask AI anything", window, cx));
                    self.rebuild(cx);
                    cx.notify();
                } else {
                    self.ask_here(None, cx);
                }
                return;
            }
            _ => {}
        }
        let query = self.query(cx).trim().to_string();
        let kind = self.kind(&query);
        let change_key = secondary && kind == Kind::Commands;
        if let Run::Command(ix) | Run::PackageTests(ix, ..) = &run
            && !change_key
        {
            note_often(&self.commands[*ix], cx);
        }
        let (action, label) = match &run {
            Run::Command(ix) => (Some(self.commands[*ix].action.boxed_clone()), self.commands[*ix].label.clone()),
            _ => (None, SharedString::default()),
        };
        let root = self.context.as_ref().map(|context| context.root.clone()).unwrap_or_default();
        let symbol = match &run {
            Run::Symbol(ix) => self.symbols.get(*ix).cloned(),
            _ => None,
        };
        let start = self.start.clone();
        if let Run::Command(ix) = &run
            && !change_key
            && let Some(select) = self.commands[*ix].action.as_any().downcast_ref::<actions::SelectTheme>()
        {
            // Commit before closing so `close` does not flash back to the previous theme.
            crate::theme::select_theme_by_id(select.0.as_ref(), cx);
        }
        // Closing gives focus back to the pane first, so the row, run after
        // this update, reaches the pane it is scoped to.
        self.close(window, cx);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| match run {
            Run::Command(_) => {
                let Some(action) = action else { return };
                if change_key {
                    // Settings › Keyboard shortcuts, recording its keys.
                    let name = action.name();
                    window.dispatch_action(Box::new(actions::OpenKeyboardShortcuts), cx);
                    window.defer(cx, move |window, cx| crate::pages::settings::keys::change_key(name, &label, window, cx));
                } else {
                    window.dispatch_action(action, cx);
                }
            }
            Run::PackageTests(_, key, package) => {
                // The store looks at the project first when the Run view
                // hasn't yet; the run waits for its tests to be listed.
                test_panes::store(cx).update(cx, |store, cx| {
                    store.ensure_root(&root, cx);
                    store.run(test_panes::store::Request::Package(key, package), cx)
                });
                let _ = workspace.update(cx, |workspace, cx| workspace.show_run_view(window, cx));
            }
            Run::File(relative) => {
                let path = root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
                let _ = workspace.update(cx, |workspace, cx| {
                    if secondary { workspace.open_file_split(path, window, cx) } else { workspace.open_file(path, window, cx) }
                });
            }
            Run::Symbol(_) => {
                if let Some(symbol) = symbol {
                    let (line, col) = symbol.place();
                    let _ = workspace.update(cx, |workspace, cx| {
                        // Shift Enter: to the side.
                        if secondary {
                            workspace.open_file_split(symbol.path.clone(), window, cx);
                        }
                        workspace.open_file_at(symbol.path, line, col, window, cx)
                    });
                }
            }
            // `#`: on the board; Ctrl Enter (and elsewhere), in Code.
            Run::Task(session) if kind == Kind::Tasks && !secondary => crate::flow_runs::open_task(session, window, cx),
            Run::Task(session) => agents_panel::open_task(session, window, cx),
            Run::Line(path, line, col) => {
                let _ = workspace.update(cx, |workspace, cx| {
                    if secondary {
                        workspace.open_file_split(path.clone(), window, cx);
                    }
                    workspace.open_file_at(path, line, col, window, cx)
                });
            }
            Run::Flow(at) => crate::pages::flows::FlowsPage::edit(&at, window, cx),
            Run::Past(chat) => crate::pages::agents::open_past(chat, window, cx),
            Run::Record(flow, id) => crate::flow_runs::runs_view::open_run(flow, id, false, window, cx),
            Run::SearchText(text) => {
                let _ = workspace.update(cx, |workspace, cx| workspace.search_files_for(&text, window, cx));
            }
            Run::Prefix(_) | Run::Suggest(_) | Run::AskHere | Run::AskAi => {}
            Run::Allow(session, approval) => {
                tasks::answer(&session, &approval, tasks::Answer::Allow, cx);
            }
            Run::Ask => {
                let prompt = match kind_of(&query) {
                    Kind::Name => format!("Tell me about {query}"),
                    _ => query,
                };
                agents_panel::ask(prompt, None, window, cx);
            }
            Run::Start => start_task(query, start, secondary, window, cx),
            Run::DeclarativeTask(label) => {
                window.dispatch_action(Box::new(actions::Spawn(label.into())), cx);
            }
        });
    }

    // Drawing.

    fn render_row(&self, ix: usize, row: &Row, selected: bool, t: &Tokens) -> AnyElement {
        let slot = self.selectable.iter().position(|entry| *entry == ix);
        let (hover, click) = (self.this.clone(), self.this.clone());
        let run = row.run.clone();
        div()
            .id(("ctrl-k-row", ix))
            .role(accesskit::Role::ListBoxOption)
            .aria_label(match &row.detail {
                Some(detail) => SharedString::from(format!("{}, {detail}", row.label)),
                None => row.label.clone(),
            })
            .aria_selected(selected)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(9.))
            .h(px(30.))
            .px(px(10.))
            .rounded(px(7.))
            .when(selected, |this| this.bg(t.surface_active))
            .when(!row.disabled, |this| this.cursor_pointer())
            .when_some(slot, |this, slot| {
                this.on_mouse_move(move |_, _, cx| {
                    let _ = hover.update(cx, |palette, cx| {
                        if palette.selected != slot {
                            palette.selected = slot;
                            palette.sync_theme_preview(cx);
                            cx.notify();
                        }
                    });
                })
                .on_click(move |event, window, cx| {
                    let secondary = {
                        let m = event.modifiers();
                        m.control || m.platform
                    };
                    let run = run.clone();
                    let _ = click.update(cx, |palette, cx| palette.run(run, secondary, window, cx));
                })
            })
            .child(match &row.glyph {
                Glyph::Icon(icon, size, ink) => kit::icon_or_spinner(*icon, *size, ink.color(t)),
                Glyph::Role(role) => kit::role_icon(*role, 15., t).into_any_element(),
                Glyph::File(name) => file_icon(Path::new(name), t.text_secondary, t).size(px(14.)).into_any_element(),
                Glyph::Key(key) => div()
                    .flex_none()
                    .min_w(px(8.))
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(key.clone())
                    .into_any_element(),
                Glyph::Badge(letters, badge) => {
                    let hue = match badge {
                        Badge::Function => t.syntax.function,
                        Badge::Type => t.syntax.type_,
                        Badge::Other => t.syntax.keyword,
                    };
                    div()
                        .flex()
                        .flex_none()
                        .justify_center()
                        .w(px(24.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(with_alpha(hue, 0x29))
                        .font_family(t.mono_font.clone())
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(hue)
                        .child(*letters)
                        .into_any_element()
                }
            })
            .child({
                let key_row = matches!(row.glyph, Glyph::Key(_));
                div()
                    .flex_none()
                    .max_w(px(300.))
                    .truncate()
                    .text_size(px(if key_row {
                        12.
                    } else if row.mono {
                        12.5
                    } else {
                        13.
                    }))
                    .when(row.mono, |this| this.font_family(t.mono_font.clone()))
                    .text_color(if row.disabled || key_row {
                        t.text_muted
                    } else if row.ai {
                        t.purple
                    } else {
                        t.text
                    })
                    .child(row.label.clone())
            })
            .when_some(row.detail.clone(), |this, detail| {
                this.child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(detail))
            })
            .child(div().flex_1())
            .when(row.dot, |this| this.child(div().flex_none().size(px(7.)).rounded_full().bg(t.yellow)))
            .when_some(row.allow.clone(), |this, (session, approval)| {
                let allow = self.this.clone();
                this.child(
                    div()
                        .id(("ctrl-k-allow", ix))
                        .control(accesskit::Role::Button, "Allow", t)
                        .flex_none()
                        .py(px(2.))
                        .px(px(8.))
                        .rounded(px(5.))
                        .bg(t.primary)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.on_primary)
                        .cursor_pointer()
                        .hover(|this| this.opacity(0.88))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let run = Run::Allow(session.clone(), approval.clone());
                            let _ = allow.update(cx, |palette, cx| palette.run(run, false, window, cx));
                        })
                        .child("Allow"),
                )
            })
            .when(row.tag.is_some() || row.keys.is_some(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .when_some(row.tag.clone(), |this, tag| {
                            this.child(
                                div()
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .bg(t.surface_subtle)
                                    .text_size(px(10.5))
                                    .line_height(px(13.))
                                    .text_color(t.text_muted)
                                    .child(tag),
                            )
                        })
                        .when_some(row.keys.clone(), |this, keys| match &row.glyph {
                            // `?`'s rows: an example as typed, not keys.
                            Glyph::Key(_) => this.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(t.text_faint)
                                    .when(!keys.starts_with(char::is_alphabetic), |this| this.font_family(t.mono_font.clone()))
                                    .child(keys),
                            ),
                            _ => this.child(kit::keys(keys, None, t)),
                        }),
                )
            })
            .into_any_element()
    }

    fn render_start(&self, ix: usize, selected: bool, t: &Tokens, cx: &App) -> AnyElement {
        let slot = self.selectable.iter().position(|entry| *entry == ix);
        let (hover, click) = (self.this.clone(), self.this.clone());
        let context = self.context.as_ref();
        let project = self
            .start
            .project
            .as_ref()
            .map(|(_, name)| name.clone())
            .or_else(|| context.map(|context| context.project_name.clone()))
            .unwrap_or_default();
        let branch: SharedString = if self.start.new_branch {
            "new branch".into()
        } else {
            context.and_then(|context| context.branch.clone()).unwrap_or_else(|| "this branch".into())
        };
        let model = self
            .start
            .model
            .as_ref()
            .and_then(|id| tasks::model_choices(cx).into_iter().find(|choice| &choice.id == id).map(|choice| choice.name))
            .unwrap_or_else(|| "default".into());
        div()
            .id(("ctrl-k-start", ix))
            .role(accesskit::Role::ListBoxOption)
            .aria_label("Start a task: plans it and starts agents")
            .aria_selected(selected)
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .pt(px(8.))
            .pb(px(9.))
            .px(px(10.))
            .rounded(px(8.))
            .when(selected, |this| this.bg(t.surface_active))
            .cursor_pointer()
            .when_some(slot, |this, slot| {
                this.on_mouse_move(move |_, _, cx| {
                    let _ = hover.update(cx, |palette, cx| {
                        if palette.selected != slot {
                            palette.selected = slot;
                            palette.sync_theme_preview(cx);
                            cx.notify();
                        }
                    });
                })
                .on_click(move |event, window, cx| {
                    let secondary = {
                        let m = event.modifiers();
                        m.control || m.platform
                    };
                    let _ = click.update(cx, |palette, cx| palette.run(Run::Start, secondary, window, cx));
                })
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text_secondary))
                    .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Start a task"))
                    .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child("plans it and starts agents"))
                    .child(div().flex_1())
                    .child(kit::keys("Enter", None, t)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(23.))
                    .child(self.chip(Chip::Project, "in", project, t))
                    .child(self.chip(Chip::Branch, "on", branch, t))
                    .child(self.chip(Chip::Mode, "mode", self.start.permission.label().into(), t))
                    .child(self.chip(Chip::Model, "model", model, t)),
            )
            .into_any_element()
    }

    fn chip(&self, chip: Chip, label: &'static str, value: SharedString, t: &Tokens) -> AnyElement {
        let this = self.this.clone();
        div()
            .id(("ctrl-k-chip", chip as usize))
            .control(accesskit::Role::Button, format!("{label} {value}: change"), t)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .py(px(2.))
            .px(px(7.))
            .rounded(px(5.))
            .bg(t.shade(0x40))
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if chip == Chip::Model {
                    // The model picker: the one every model choice opens.
                    let Some(current) = this.upgrade().map(|palette| palette.read(cx).start.model.clone()) else { return };
                    let this = this.clone();
                    let _ = this.update(cx, |palette, cx| {
                        palette.chip = None;
                        cx.notify();
                    });
                    crate::ai::picker::Request::new(MODEL_CHIP, current.or_else(|| tasks::default_model(cx))).tools().open(
                        window,
                        cx,
                        move |model, _, _, cx| {
                            let _ = this.update(cx, |palette, cx| {
                                palette.start.model = Some(model);
                                cx.notify();
                            });
                        },
                    );
                    return;
                }
                let _ = this.update(cx, |palette, cx| palette.toggle_chip(chip, window, cx));
            })
            .when(chip == Chip::Model, |this| this.child(crate::ai::picker::anchor(MODEL_CHIP)))
            .child(div().text_size(px(11.)).text_color(t.text_muted).child(label))
            .child(div().text_size(px(11.5)).text_color(t.text).child(value))
            .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
            .into_any_element()
    }

    /// Open (or close) `chip`'s menu. A click on the chip focuses the chip
    /// itself, out of the field's keys: focus goes back to the field, where
    /// ↑/↓, Enter and Esc work the menu.
    fn toggle_chip(&mut self, chip: Chip, window: &mut Window, cx: &mut Context<Self>) {
        self.chip = if self.chip == Some(chip) { None } else { Some(chip) };
        self.chip_at = None;
        self.input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// The open chip's choices, under the start block: scrolled when long,
    /// the keys' row lit, and where it lies kept, so a press on it (below
    /// the palette) is no press outside.
    fn chip_menu(&self, chip: Chip, window: &Window, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let this = self.this.clone();
        let choices = self.chip_choices(chip, window, cx);
        let at = self.chip_at.or_else(|| choices.iter().position(|(_, chosen, _)| *chosen));
        let bounds = self.chip_menu_bounds.clone();
        div()
            .relative()
            .w(px(220.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(10.))
            .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
            .occlude()
            .child(canvas(move |area, _, _| bounds.set(Some(area)), |_, _, _, _| {}).absolute().size_full())
            .child(div().id("ctrl-k-chip-choices").flex().flex_col().max_h(px(240.)).overflow_y_scroll().p(px(5.)).gap(px(1.)).children(
                choices.into_iter().enumerate().map(|(ix, (label, chosen, apply))| {
                    let this = this.clone();
                    let apply = Rc::new(apply);
                    div()
                        .id(("ctrl-k-chip-choice", ix))
                        .control(accesskit::Role::MenuItem, label.clone(), &t)
                        .aria_selected(chosen)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(9.))
                        .h(px(26.))
                        .px(px(9.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(at == Some(ix), |this| this.bg(t.surface_active))
                        .hover(|this| this.bg(t.surface_hover))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            let apply = apply.clone();
                            let _ = this.update(cx, |palette, cx| {
                                apply(&mut palette.start);
                                palette.close_chip(cx);
                                palette.input.read(cx).focus_handle(cx).focus(window, cx);
                            });
                        })
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(label))
                        .when(chosen, |this| this.child(kit::keys("✓", None, &t)))
                }),
            ))
            .into_any_element()
    }

    fn close_chip(&mut self, cx: &mut Context<Self>) {
        self.chip = None;
        self.chip_at = None;
        self.chip_menu_bounds.set(None);
        cx.notify();
    }

    /// ↑/↓ while a chip's menu is open move through it; false when none is.
    fn move_in_chip(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(chip) = self.chip.filter(|chip| *chip != Chip::Model) else { return false };
        let choices = self.chip_choices(chip, window, cx);
        if choices.is_empty() {
            return true;
        }
        let count = choices.len() as isize;
        let from = self.chip_at.or_else(|| choices.iter().position(|(_, chosen, _)| *chosen)).unwrap_or(0) as isize;
        self.chip_at = Some((from + delta).rem_euclid(count) as usize);
        cx.notify();
        true
    }

    /// Enter while a chip's menu is open picks its lit row; false when none
    /// is open.
    fn pick_in_chip(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(chip) = self.chip.filter(|chip| *chip != Chip::Model) else { return false };
        let choices = self.chip_choices(chip, window, cx);
        let at = self.chip_at.or_else(|| choices.iter().position(|(_, chosen, _)| *chosen));
        if let Some((_, _, apply)) = at.and_then(|at| choices.into_iter().nth(at)) {
            apply(&mut self.start);
        }
        self.close_chip(cx);
        true
    }

    fn chip_choices(&self, chip: Chip, window: &Window, cx: &App) -> Vec<(SharedString, bool, Box<dyn Fn(&mut Start)>)> {
        let mut choices: Vec<(SharedString, bool, Box<dyn Fn(&mut Start)>)> = Vec::new();
        match chip {
            Chip::Project => {
                for entry in crate::projects::picker::listing("", window, cx).open {
                    let ix = entry.open.unwrap_or_default();
                    let shown = entry.shown;
                    let chosen = match &self.start.project {
                        Some((chosen, _)) => *chosen == ix,
                        None => shown,
                    };
                    let name = entry.name.clone();
                    choices.push((entry.name, chosen, Box::new(move |start| start.project = (!shown).then(|| (ix, name.clone())))));
                }
            }
            Chip::Branch => {
                let current = self.context.as_ref().and_then(|context| context.branch.clone()).unwrap_or_else(|| "this branch".into());
                choices.push(("new branch".into(), self.start.new_branch, Box::new(|start| start.new_branch = true)));
                choices.push((current, !self.start.new_branch, Box::new(|start| start.new_branch = false)));
            }
            Chip::Mode => {
                for permission in [Permission::Ask, Permission::AlwaysAllow] {
                    choices.push((
                        permission.label().into(),
                        self.start.permission == permission,
                        Box::new(move |start| start.permission = permission),
                    ));
                }
            }
            // The model chip opens the model picker instead.
            Chip::Model => {}
        }
        choices
    }

    /// The keys and what they do; Tab asks in the chat you're in, when one
    /// is (`in_chat`).
    fn render_footer(&self, kind: Kind, query: &str, in_chat: bool, t: &Tokens) -> impl IntoElement {
        let secondary_enter = actions::keys_name(actions::secondary!("enter"));
        let secondary_enter: &str = &secondary_enter;
        let first = self.entries.first();
        let hints: Vec<(&str, &str)> = match kind {
            _ if self.answer_shown(query) => vec![("Tab", "asked AI"), ("Enter", "continue in chat"), ("Esc", "close")],
            _ if self.asking && self.prefix.is_none() => vec![("Enter", "ask AI"), ("Esc", "close")],
            Kind::Home => vec![("↑↓", "move"), ("Enter", "open"), ("Tab", "ask AI"), (">", "commands"), ("@", "symbols")],
            Kind::Name if matches!(first, Some(Entry::Nothing(..))) => vec![("Enter", "pick"), ("Esc", "close")],
            Kind::Name if matches!(first, Some(Entry::Reading(..))) => vec![("↑↓", "move"), ("Enter", "open"), ("Esc", "close")],
            Kind::Name => vec![("Enter", "open"), (secondary_enter, "open beside"), ("Tab", "ask AI")],
            Kind::Sentence => vec![
                ("Enter", "start the task"),
                ("Tab", if in_chat { "ask in this chat" } else { "ask AI" }),
                (secondary_enter, "start and open it"),
            ],
            Kind::Help => vec![("↑↓", "move"), ("Enter", "pick"), ("Esc", "close")],
            Kind::Commands => vec![("Enter", "run"), (secondary_enter, "change its key"), ("Esc", "close")],
            Kind::Line => vec![("Enter", "go"), ("Esc", "close")],
            Kind::FileSymbols | Kind::ProjectSymbols => vec![("Enter", "go"), ("Shift Enter", "open to the side"), ("Esc", "close")],
            Kind::Tasks => vec![("Enter", "open"), (secondary_enter, "open in Code"), ("Esc", "close")],
            Kind::Bookmarks => vec![("Enter", "go"), (secondary_enter, "open beside"), ("Esc", "close")],
        };
        div().flex().flex_none().items_center().gap(px(12.)).pt(px(7.)).pb(px(8.)).px(px(12.)).bg(t.shade(0x2e)).children(
            hints.into_iter().map(|(keys, label)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .py(px(1.))
                            .px(px(5.))
                            .rounded(px(4.))
                            .bg(t.surface_active)
                            .font_family(t.mono_font.clone())
                            .text_size(px(10.5))
                            .text_color(t.text_secondary)
                            .child(keys.to_string()),
                    )
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(label.to_string()))
            }),
        )
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return Empty.into_any_element();
        }
        let t = tokens(cx);
        let query = self.query(cx);
        let kind = self.kind(&query);
        let selected_entry = self.selectable.get(self.selected).copied();
        let mut start_ix = None;
        let rows: Vec<AnyElement> = self
            .entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| match entry {
                Entry::Section(label) => div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .pt(px(8.))
                    .pb(px(3.))
                    .px(px(10.))
                    .child(kit::section_label(label.clone(), t.text_muted))
                    .into_any_element(),
                Entry::Row(row) => self.render_row(ix, row, selected_entry == Some(ix), &t),
                Entry::Start => {
                    start_ix = Some(ix);
                    self.render_start(ix, selected_entry == Some(ix), &t, cx)
                }
                Entry::Preview(lines, at, language) => Self::render_preview(lines, *at, language, &t, cx),
                Entry::LineTip => Self::render_line_tip(&t),
                Entry::Scope(found) => self.render_scope(*found, &t),
                Entry::Nothing(name, meant) => self.render_nothing(name, meant.as_ref(), &t),
                Entry::Reading(read, total) => Self::render_reading(*read, *total, &t),
                Entry::MoreComing => Self::render_more_coming(&t),
            })
            .collect();
        let answer = self.answer.as_ref().filter(|answer| answer.query == query.trim()).map(|answer| self.render_answer(answer, &t));
        // Nothing to pick: why, under what the list says.
        let listed =
            self.entries.iter().any(|entry| matches!(entry, Entry::Row(_) | Entry::Start | Entry::Nothing(..) | Entry::Preview(..)));
        let empty = (answer.is_none() && !listed && kind != Kind::Line).then(|| {
            let text: SharedString = match kind {
                _ if self.asking && self.prefix.is_none() => "Type a question: Enter asks AI, the answer shows here".into(),
                Kind::FileSymbols | Kind::ProjectSymbols => self.symbols_note.clone().unwrap_or_else(|| "No symbols match".into()),
                Kind::Tasks => "No tasks, flows or runs match".into(),
                Kind::Commands => "No commands match".into(),
                Kind::Bookmarks => {
                    if self.context.as_ref().is_some_and(|ctx| ctx.bookmarks.is_empty()) {
                        "No bookmarks yet — run Toggle bookmark to mark a line".into()
                    } else {
                        "No bookmarks match".into()
                    }
                }
                _ => "No matches".into(),
            };
            div().py(px(14.)).px(px(10.)).text_size(px(12.5)).text_color(t.text_muted).child(text)
        });
        let chip_menu = self.chip.filter(|chip| start_ix.is_some() && *chip != Chip::Model).map(|chip| {
            let left = match chip {
                Chip::Project => 40.,
                Chip::Branch => 119.,
                Chip::Mode | Chip::Model => 239.,
            };
            // Over everything and kept in the window: it hangs below the
            // palette, and its rows take clicks wherever they are drawn.
            div().absolute().top(px(6. + 57. + 2.)).left(px(left)).child(
                deferred(anchored().child(crate::motion::pop_in("palette-chip-menu-in", self.chip_menu(chip, window, cx), -5., cx)))
                    .with_priority(1),
            )
        });
        let card = div()
            .id("dove-ctrl-k")
            .relative()
            .flex()
            .flex_col()
            .w(width_in(window.viewport_size().width))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(12.))
            .shadow(vec![Tokens::drop_shadow(&t, 18., 48., 0xc0)])
            .font_family(t.ui_font.clone())
            .occlude()
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                // The field is the dropdown's own: a press there keeps it.
                let in_field = this
                    .workspace
                    .upgrade()
                    .and_then(|workspace| workspace.read(cx).command_field_bounds())
                    .is_some_and(|bounds| bounds.contains(&event.position));
                // A chip's menu hangs below the palette: a press on it picks.
                let in_menu = this.chip.is_some() && this.chip_menu_bounds.get().is_some_and(|bounds| bounds.contains(&event.position));
                if in_field || in_menu || crate::ai::picker::holds(event.position, cx) {
                    return;
                }
                if this.chip.is_some() {
                    // Outside an open menu: the menu closes, not the palette.
                    this.close_chip(cx);
                } else {
                    this.close_outside(window, cx);
                }
            }))
            .child(
                div()
                    .id("dove-ctrl-k-list")
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .p(px(6.))
                    .max_h(list_max_in(window.viewport_size().height))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows)
                    .children(answer)
                    .children(empty),
            )
            .child(self.render_footer(kind, &query, agents_panel::shown_task(cx).is_some(), &t))
            .children(chip_menu);
        crate::motion::pop_in(ElementId::NamedInteger("palette-in".into(), self.open_generation), card, -8., cx)
    }
}

/// Start a task with `prompt` as the chips say: in another open project
/// (shown first), on a new branch (`task/<words>`, `-2` and on when taken,
/// in a worktree of its own so your checkout stays as it is), then open it
/// when `open`. With no commit to branch from, or when the worktree can't
/// be made, it starts in the project as it is: the prompt is never lost.
fn start_task(prompt: String, start: Start, open: bool, window: &mut Window, cx: &mut App) {
    if let Some((ix, _)) = start.project {
        crate::projects::picker::run(crate::projects::picker::Pick::Project { root: PathBuf::new(), open: Some(ix) }, window, cx);
    }
    // Once the project shows (its `PaneDeps`), on the branch asked for.
    window.defer(cx, move |window, cx| {
        let Some(root) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf()) else {
            return;
        };
        let options = StartOptions { permission: start.permission, model: start.model };
        if !start.new_branch {
            start_in(root, prompt, options, open, window, cx);
            return;
        }
        let name = branch_name(&prompt);
        let made = cx.background_executor().spawn({
            let root = root.clone();
            async move {
                use crate::shell::branches;
                if !branches::has_commit(&root) {
                    return Ok(None);
                }
                let trees = branches::task_trees(&root);
                let name = branches::unused_branch(&root, &name, &trees);
                branches::create_worktree(&root, &name, &trees).map(Some)
            }
        });
        window
            .spawn(cx, async move |cx| {
                let made = made.await;
                let _ = cx.update(|window, cx| match made {
                    Ok(Some(tree)) => {
                        if let Some(left_out) = tree.left_out {
                            crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, left_out.to_string());
                        }
                        start_in(tree.path, prompt, options, open, window, cx);
                    }
                    Ok(None) => {
                        let said = "Nothing is committed here yet, so the task works in the project folder, not on a branch of its own";
                        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, said);
                        start_in(root, prompt, options, open, window, cx);
                    }
                    Err(err) => {
                        let said = format!("Couldn't make a branch for the task, so it works on the current branch: {err}");
                        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, said);
                        start_in(root, prompt, options, open, window, cx);
                    }
                });
            })
            .detach();
    });
}

/// Start the task in `root`, and open it when `open`.
fn start_in(root: PathBuf, prompt: String, options: StartOptions, open: bool, window: &mut Window, cx: &mut App) {
    if let Some(session) = tasks::start_in(root, prompt, Vec::new(), options, window, cx)
        && open
    {
        agents_panel::open_task(session, window, cx);
    }
}

/// `task/` and the first two things `prompt` names, as git takes them: its
/// words without the small ones and the verbs that ask for work, a number
/// staying with the word before it. "make tabs remember their scroll
/// position" → "task/tabs-scroll", "write the PR #42 review notes" →
/// "task/pr-42-notes".
pub(crate) fn branch_name(prompt: &str) -> String {
    const SKIP: [&str; 44] = [
        "a", "an", "the", "to", "of", "in", "on", "for", "and", "or", "it", "its", "my", "our", "your", "their", "them", "this", "that",
        "with", "from", "into", "about", "so", "be", "is", "are", "make", "write", "add", "fix", "remove", "update", "change", "remember",
        "review", "show", "get", "let", "use", "keep", "please", "can", "should",
    ];
    let mut units: Vec<String> = Vec::new();
    for word in prompt.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !word.is_empty()) {
        let word = word.to_lowercase();
        if word.chars().all(|c| c.is_ascii_digit()) {
            // "PR #42": the number belongs to the word before it.
            if let Some(last) = units.last_mut() {
                last.push('-');
                last.push_str(&word);
                continue;
            }
        }
        if !SKIP.contains(&word.as_str()) {
            units.push(word);
        }
    }
    let slug = if units.is_empty() {
        prompt.split_whitespace().take(3).map(str::to_lowercase).collect::<Vec<_>>().join("-")
    } else {
        units.into_iter().take(2).collect::<Vec<_>>().join("-")
    };
    let slug: String = slug.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    // No ASCII word to name it by ("исправь баг"): `task/new`.
    let slug = slug.trim_matches('-');
    format!("task/{}", if slug.is_empty() { "new" } else { slug })
}

/// The test project under `root` that holds `file` (the innermost) and the
/// package of it `file` is in: the project's key and the package's name.
fn package_in(root: &Path, custom: Option<&dove_tests::CustomConfig>, file: &Path) -> Option<(String, String)> {
    let project = dove_tests::detect(root, custom)
        .into_iter()
        .filter(|project| file.starts_with(&project.root))
        .max_by_key(|project| project.root.components().count())?;
    let package = dove_tests::runner(project.kind).package_of(&project, file)?;
    Some((project.key(), package))
}

/// A request as its row says it: "Reviewer wants to run cargo test -p x",
/// or of a longer command its program and subcommand ("cargo test…"; the
/// task view shows all of it, and the row offers no Allow).
pub fn request_label(role: Role, request: &tasks::Request) -> String {
    let parts = tasks::request_parts(&request.title, request.detail.as_deref());
    let what = match (&parts.command, &parts.subject) {
        (Some(command), _) if tasks::fits_a_line(request) => command.clone(),
        (Some(command), _) => {
            format!("{}…", command.split_whitespace().take_while(|word| !word.starts_with('-')).take(2).collect::<Vec<_>>().join(" "))
        }
        (None, Some(subject)) => subject.clone(),
        (None, None) => String::new(),
    };
    let verb = if parts.verb == "asks" { "asks:" } else { parts.verb };
    format!("{} {verb} {what}", role.label()).trim_end().to_string()
}

/// What a task row says about where the task is.
fn task_state(task: &TaskSummary) -> String {
    match task.column {
        Column::NeedsYou => "needs you".into(),
        Column::Working => {
            let agents = task.working_agents().max(task.agents.len());
            if agents > 1 { format!("working · {agents} agents") } else { "working".into() }
        }
        Column::ReadyToReview => "ready to review".into(),
        Column::Done => format!("done {}", when(&chrono::Local::now(), task.last_activity.elapsed())),
    }
}

/// "today", "yesterday", "3 days ago", "last week", "3 weeks ago": how long
/// before `now` something `elapsed` ago was, in calendar days.
fn when<Tz: chrono::TimeZone>(now: &chrono::DateTime<Tz>, elapsed: Duration) -> String {
    let days = crate::display_fmt::calendar_days_ago(now, Duration::from_secs(elapsed.as_secs()));
    match days {
        0 => "today".into(),
        1 => "yesterday".into(),
        2..=6 => format!("{days} days ago"),
        7..=13 => "last week".into(),
        _ => format!("{} weeks ago", days / 7),
    }
}

/// `path` relative to `root`, with `/`.
fn relative(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root).ok().map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

/// Where a file is, as a row says it: its folder's last two names
/// ("crates/dove-git/src" → "dove-git/src"), enough to tell files apart.
fn short_dir(dir: &str) -> &str {
    match dir.rmatch_indices('/').nth(1) {
        Some((ix, _)) => &dir[ix + 1..],
        None => dir,
    }
}

/// Files a text search looks through for its rows at most.
const TEXT_FILES: usize = 50;

/// Up to `limit` of `files` (relative to `root`) whose text `plan` matches,
/// each with the word around its first match: docs first (code is what
/// the Symbols group is for), then in `files`' order.
fn text_matches_indexed(
    root: &Path,
    files: &[String],
    plan: &find::SearchPlan,
    trigrams: Option<&crate::project::trigram::TrigramSnapshot>,
    limit: usize,
    cancel: &Arc<AtomicBool>,
) -> Vec<(String, String)> {
    let mut found = Vec::new();
    find::search_indexed(root, files, &find::Scope::default(), plan, trigrams, cancel, |batch| {
        for file in batch.found {
            if let Some(hit) = file.hits.first()
                && let Some(range) = hit.ranges.first()
            {
                found.push((file.relative, word_at(&hit.preview, range.clone()).to_string()));
            }
        }
        found.len() < TEXT_FILES
    });
    found.sort_by_key(|(file, _)| !is_prose(file));
    found.truncate(limit);
    found
}

#[cfg(test)]
fn text_matches(root: &Path, files: &[String], re: &regex::Regex, limit: usize, cancel: &Arc<AtomicBool>) -> Vec<(String, String)> {
    let mut found = Vec::new();
    find::search(root, files, &find::Scope::default(), re, cancel, |batch| {
        for file in batch.found {
            if let Some(hit) = file.hits.first()
                && let Some(range) = hit.ranges.first()
            {
                found.push((file.relative, word_at(&hit.preview, range.clone()).to_string()));
            }
        }
        found.len() < TEXT_FILES
    });
    found.sort_by_key(|(file, _)| !is_prose(file));
    found.truncate(limit);
    found
}

/// Whether `file` is prose (docs, notes) rather than code or data.
fn is_prose(file: &str) -> bool {
    let extension = file.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase());
    matches!(extension.as_deref(), Some("md" | "markdown" | "txt" | "rst" | "adoc"))
}

/// The word `range` falls in within `text`, with the dots, underscores,
/// dashes and colons of a setting's or path's name ("gutter.debounce_ms"),
/// without one that ends a sentence.
fn word_at(text: &str, range: Range<usize>) -> &str {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | ':');
    let start = text[..range.start].char_indices().rev().take_while(|(_, c)| part(*c)).last().map_or(range.start, |(ix, _)| ix);
    let end = text[range.end..].char_indices().find(|(_, c)| !part(*c)).map_or(text.len(), |(ix, _)| range.end + ix);
    text[start..end].trim_end_matches(['.', ':', '-'])
}

/// Whether a command opens a setting (Settings, its pages, a theme).
fn is_setting(command: &CommandSpec) -> bool {
    let name = command.action.name();
    name.contains("Settings") || name.contains("SelectTheme")
}

/// What a symbol's row says: its kind in a word, and where it is.
fn symbol_detail(symbol: &Symbol, root: Option<&Path>) -> String {
    let file = root
        .and_then(|root| symbol.path.strip_prefix(root).ok())
        .and_then(|relative| relative.file_name())
        .or_else(|| symbol.path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let kind = match symbol.kind_label() {
        "function" => "fn",
        kind => kind,
    };
    match &symbol.container {
        Some(container) => format!("{kind} · {container}"),
        None => format!("{kind} · {file}:{}", symbol.line()),
    }
}

/// What a command is matched on: its name, its detail and its extra words.
fn command_key(command: &CommandSpec) -> String {
    format!("{} {} {}", command.label, command.detail.as_deref().unwrap_or_default(), command.words)
}

/// The commands listed for `query` (`keys`: what each is matched on), best
/// first. One known by an extra word ("pair": Start Live Share) counts as
/// named, after the labels the query is in and before those it is only
/// scattered through. One that can't run now (it needs a project and none
/// is open) is listed only once the query names it, after those that can.
fn listed_commands(commands: &[CommandSpec], keys: &[String], query: &str) -> Vec<fuzzy::Hit> {
    // Lower case: a capital would make the match case-sensitive.
    let typed = query.trim().to_lowercase();
    let ranked =
        fuzzy::rank_labeled(&typed, commands.iter().zip(keys).map(|(command, key)| (command.label.as_str(), key.as_str())), usize::MAX);
    let in_label = |hit: &fuzzy::Hit| commands[hit.ix].label.to_lowercase().contains(&typed);
    let (known, mut others): (Vec<fuzzy::Hit>, Vec<fuzzy::Hit>) =
        ranked.into_iter().partition(|hit| !in_label(hit) && commands[hit.ix].known_as(&typed));
    let at = others.iter().position(|hit| !in_label(hit)).unwrap_or(others.len());
    others.splice(at..at, known.into_iter().map(|hit| fuzzy::Hit { score: hit.score.max(1), ..hit }));
    let mut ranked = others;
    if query.is_empty() {
        ranked.retain(|hit| commands[hit.ix].unavailable.is_none());
    } else {
        // Stable: rank order within each.
        ranked.sort_by_key(|hit| commands[hit.ix].unavailable.is_some());
    }
    ranked
}

/// The commands that can run now whose name or detail has `sentence` as
/// typed ("work with a teammate": Start and Join Live Share).
fn commands_saying(commands: &[CommandSpec], keys: &[String], sentence: &str) -> Vec<usize> {
    let typed = sentence.trim().to_lowercase();
    (0..commands.len()).filter(|ix| commands[*ix].unavailable.is_none() && keys[*ix].to_lowercase().contains(&typed)).collect()
}

/// How often each command was run from Ctrl K, by its action's name.
#[derive(Default)]
struct Often(HashMap<String, u32>);

impl Global for Often {}

fn often_path() -> PathBuf {
    crate::settings::config_dir().join("ctrl-k-often.json")
}

/// Count `command` as run.
fn note_often(command: &CommandSpec, cx: &mut App) {
    if !cx.has_global::<Often>() {
        let stored = std::fs::read_to_string(often_path()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        cx.set_global(Often(stored));
    }
    let often = cx.global_mut::<Often>();
    *often.0.entry(command.action.name().to_string()).or_default() += 1;
    if let Ok(text) = serde_json::to_string(&often.0) {
        let _ = std::fs::write(often_path(), text);
    }
}

/// The commands run most (from Ctrl K), else the ones a new user reaches
/// for: run the tests, start a task.
fn often(commands: &[CommandSpec]) -> Vec<usize> {
    let counts: HashMap<String, u32> =
        std::fs::read_to_string(often_path()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    ranked_often(commands, &counts)
}

fn ranked_often(commands: &[CommandSpec], counts: &HashMap<String, u32>) -> Vec<usize> {
    let mut used: Vec<(usize, u32)> = commands
        .iter()
        .enumerate()
        .filter(|(_, command)| command.unavailable.is_none())
        .filter_map(|(ix, command)| counts.get(command.action.name()).map(|count| (ix, *count)))
        .collect();
    used.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut picked: Vec<usize> = used.into_iter().map(|(ix, _)| ix).collect();
    for fallback in [actions::TestProject.name(), actions::NewTask.name()] {
        if let Some(ix) = commands.iter().position(|command| command.action.name() == fallback && command.unavailable.is_none())
            && !picked.contains(&ix)
        {
            picked.push(ix);
        }
    }
    picked
}

/// Where the row keyed `chosen` sits now among `keys`.
fn kept_at<K: PartialEq>(keys: &[Option<K>], chosen: Option<&K>) -> Option<usize> {
    let chosen = chosen?;
    keys.iter().position(|key| key.as_ref() == Some(chosen))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    use crate::theme::ThemeKey;

    #[test]
    fn only_ctrl_and_a_chord_key_after_ctrl_k_is_a_chord() {
        let run = |keys: &'static str| match chord(&Keystroke::parse(keys).unwrap()) {
            Some(Chord::Shortcuts) => "shortcuts".to_string(),
            Some(Chord::Action(make)) => make().name().to_string(),
            None => "typing".to_string(),
        };
        assert_eq!(run("ctrl-s"), "shortcuts");
        assert_eq!(run("ctrl-f"), "dove::FormatSelection");
        assert_eq!(run("ctrl-\\"), "dove::SplitDown");
        assert_eq!(run("ctrl-c"), "dove::ToggleLineComment", "Ctrl / shows the keys, so the line comment is Ctrl K Ctrl C");
        // Plain letters are typing; other modifiers aren't the chord.
        assert_eq!(run("f"), "typing");
        assert_eq!(run("ctrl-shift-f"), "typing");
        assert_eq!(run("ctrl-alt-s"), "typing");
        let k = if cfg!(target_os = "macos") { "⌘ K ⌘ F" } else { "Ctrl K Ctrl F" };
        assert_eq!(chord_name("f").as_ref(), k, "in the chips' style");
    }

    #[test]
    fn a_query_is_a_name_a_sentence_or_a_prefixed_list() {
        assert_eq!(kind_of(""), Kind::Home);
        assert_eq!(kind_of("  "), Kind::Home);
        assert_eq!(kind_of("debounce"), Kind::Name);
        assert_eq!(kind_of("gutter debounce"), Kind::Name);
        assert_eq!(kind_of("make tabs remember their scroll position"), Kind::Sentence);
        assert_eq!(kind_of("src/a.rs src/b.rs src/c.rs"), Kind::Name);
        assert_eq!(kind_of(">theme"), Kind::Commands);
        assert_eq!(kind_of("@spawn"), Kind::FileSymbols);
        assert_eq!(kind_of("#gutter"), Kind::Tasks);
        assert_eq!(kind_of("?"), Kind::Help);
        assert_eq!(kind_of(":88"), Kind::Line);
        assert_eq!(kind_of("'main"), Kind::Bookmarks);
        assert_eq!(rest(" :88:12 "), "88:12");
        assert_eq!(rest(">"), "");
    }

    #[test]
    fn a_sentence_looks_for_its_telling_words_and_names_its_branch() {
        assert_eq!(
            keywords("make tabs remember their scroll position"),
            ["tabs", "remember", "their", "scroll", "position"]
                .iter()
                .filter(|w| **w != "their")
                .map(|w| w.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(branch_name("make tabs remember their scroll position"), "task/tabs-scroll");
        assert_eq!(branch_name("write the PR #42 review notes"), "task/pr-42-notes");
        assert_eq!(branch_name("fix the flaky watcher test"), "task/flaky-watcher");
        // Only small words and verbs: the first words as they are.
        assert_eq!(branch_name("fix it"), "task/fix-it");
        assert_eq!(branch_name("42"), "task/42");
    }

    #[test]
    fn often_prefers_what_was_run_then_tests_and_a_new_task() {
        let commands = actions::commands("in ~", &ThemeKey::dark(), true, true);
        let name = |ix: usize| commands[ix].action.name();
        let fresh = ranked_often(&commands, &HashMap::new());
        assert_eq!(fresh.iter().map(|ix| name(*ix)).collect::<Vec<_>>(), [actions::TestProject.name(), actions::NewTask.name()]);
        let counts: HashMap<String, u32> =
            [(actions::NewTerminal.name().to_string(), 5), (actions::OpenSettings.name().to_string(), 2)].into_iter().collect();
        let used = ranked_often(&commands, &counts);
        assert_eq!(name(used[0]), actions::NewTerminal.name());
        assert_eq!(name(used[1]), actions::OpenSettings.name());
    }

    /// A project no test runner serves (a README and nothing else) offers
    /// no Run tests: not among Often, not when its name is typed.
    #[test]
    fn an_empty_project_offers_no_run_tests() {
        let dir = std::env::temp_dir().join(format!("dove-palette-no-tests-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# empty\n").unwrap();
        assert!(dove_tests::detect(&dir, None).is_empty(), "a README is no test project");
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"x\"\nversion = \"0.1.0\"\n").unwrap();
        assert!(!dove_tests::detect(&dir, None).is_empty(), "a cargo package is");
        let _ = std::fs::remove_dir_all(&dir);

        let mut commands = actions::commands("in ~", &ThemeKey::dark(), true, true);
        actions::no_tests(&mut commands);
        let name = |ix: usize| commands[ix].action.name();
        let fresh = ranked_often(&commands, &HashMap::new());
        assert_eq!(fresh.iter().map(|ix| name(*ix)).collect::<Vec<_>>(), [actions::NewTask.name()]);
        let keys: Vec<String> = commands.iter().map(|command| command.label.to_string()).collect();
        let typed = listed_commands(&commands, &keys, "run tests");
        assert!(
            typed.iter().all(|hit| commands[hit.ix].action.name() != actions::TestProject.name() || commands[hit.ix].unavailable.is_some())
        );
        // Without a project it still says to open one first.
        let mut closed = actions::commands("in ~", &ThemeKey::dark(), true, false);
        actions::no_tests(&mut closed);
        assert!(closed.iter().all(|command| command.unavailable.as_deref() != Some(actions::NO_TESTS)));
    }

    #[test]
    fn a_file_row_names_its_folder_by_its_last_two_names() {
        assert_eq!(short_dir("crates/dove-git/src"), "dove-git/src");
        assert_eq!(short_dir("dove/src"), "dove/src");
        assert_eq!(short_dir("docs"), "docs");
    }

    #[test]
    fn a_text_match_shows_the_whole_name_it_is_in() {
        let at = |text: &str, query: &str| {
            let start = text.find(query).unwrap();
            word_at(text, start..start + query.len()).to_string()
        };
        assert_eq!(at("Set `gutter.debounce_ms` to 0 to redraw at once.", "debounce"), "gutter.debounce_ms");
        assert_eq!(at("It waits for the debounce.", "debounce"), "debounce");
        assert_eq!(at("debounce", "debounce"), "debounce");
        assert_eq!(at("é debounce_ms: 150", "debounce"), "debounce_ms");
    }

    #[test]
    fn text_matches_lists_docs_that_say_it_before_code() {
        let root = std::env::temp_dir().join(format!("dove-ctrl-k-text-{}", std::process::id()));
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/settings.md"), "# Gutter\n\nSet gutter.debounce_ms to 0.\n").unwrap();
        std::fs::write(root.join("a.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("b.rs"), "let debounce = 150;\n").unwrap();
        let files: Vec<String> = ["a.rs", "b.rs", "docs/settings.md"].map(String::from).into();
        let re = find::matcher("debounce", find::Options::default()).unwrap().unwrap();
        let cancel = Arc::default();
        let found = text_matches(&root, &files, &re, 1, &cancel);
        assert_eq!(found, [("docs/settings.md".to_string(), "gutter.debounce_ms".to_string())]);
        assert_eq!(text_matches(&root, &files, &re, 5, &cancel).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn run_tests_names_the_package_a_file_is_in_from_the_manifests() {
        let root = std::env::temp_dir().join(format!("dove-ctrl-k-package-{}", std::process::id()));
        std::fs::create_dir_all(root.join("crates/dove-git/src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n").unwrap();
        std::fs::write(root.join("crates/dove-git/Cargo.toml"), "[package]\nname = \"dove-git\"\nversion = \"0.1.0\"\n").unwrap();
        std::fs::write(root.join("crates/dove-git/src/lib.rs"), "pub mod gutter;\n").unwrap();
        std::fs::write(root.join("crates/dove-git/src/gutter.rs"), "#[test]\nfn t() {}\n").unwrap();
        let found = package_in(&root, None, &root.join("crates/dove-git/src/gutter.rs"));
        let project = dove_tests::detect(&root, None).into_iter().next().unwrap();
        assert_eq!(found, Some((project.key(), "dove-git".to_string())));
        // A file outside every package names none.
        assert_eq!(package_in(&root, None, &root.join("README.md")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_request_row_says_who_wants_what_in_a_few_words() {
        let request = |title: &str, detail: Option<&str>| tasks::Request {
            id: "1".into(),
            title: title.to_string().into(),
            detail: detail.map(|detail| detail.to_string().into()),
            waits: tasks::Waits::Permission,
            offers: Vec::new(),
            expires_at: None,
        };
        assert_eq!(
            request_label(Role::Reviewer, &request("[Reviewer1] $ cargo test -p dove-git gutter::", None)),
            "Reviewer wants to run cargo test -p dove-git gutter::"
        );
        assert_eq!(
            request_label(Role::Reviewer, &request("$ cargo test -p dove-git gutter:: --nocapture", None)),
            "Reviewer wants to run cargo test…"
        );
        assert_eq!(
            request_label(Role::Reviewer, &request("$ git status", Some("git status\nrm -rf target"))),
            "Reviewer wants to run git status…"
        );
        assert_eq!(request_label(Role::Tester, &request("$ npm", None)), "Tester wants to run npm");
        assert_eq!(
            request_label(Role::Worker, &request("[Worker2] Delete crates/dove/src/settings_v1/mod.rs", None)),
            "Worker wants to delete crates/dove/src/settings_v1/mod.rs"
        );
        assert_eq!(request_label(Role::Ai, &request("Which branch should I use?", None)), "AI asks: Which branch should I use?");
    }

    #[test]
    fn done_tasks_say_when() {
        use chrono::TimeZone as _;
        let noon = chrono::Utc.with_ymd_and_hms(2026, 3, 4, 12, 0, 0).unwrap();
        assert_eq!(when(&noon, Duration::from_secs(3600)), "today");
        assert_eq!(when(&noon, Duration::from_secs(9 * 86_400)), "last week");
        assert_eq!(when(&noon, Duration::from_secs(22 * 86_400)), "3 weeks ago");
        // Just after midnight an hour ago is yesterday, whatever the clock says.
        let after_midnight = chrono::Utc.with_ymd_and_hms(2026, 3, 4, 0, 5, 0).unwrap();
        assert_eq!(when(&after_midnight, Duration::from_secs(3600)), "yesterday");
    }

    #[test]
    fn without_a_project_the_commands_list_what_works_there() {
        let commands = actions::commands("in ~", &ThemeKey::dark(), true, false);
        let keys: Vec<String> = commands.iter().map(|command| command.label.to_string()).collect();
        let listed = listed_commands(&commands, &keys, "");
        assert!(listed.iter().all(|hit| commands[hit.ix].unavailable.is_none()));
        let named = listed_commands(&commands, &keys, "new terminal");
        assert!(named.iter().any(|hit| commands[hit.ix].unavailable.is_some()));
    }

    #[test]
    fn words_for_working_with_a_teammate_find_live_share() {
        let commands = actions::commands("in ~", &ThemeKey::dark(), true, true);
        let keys: Vec<String> = commands.iter().map(command_key).collect();
        // What a typed name lists: the first few commands it names.
        let listed = |query: &str| -> Vec<&str> {
            let hits = listed_commands(&commands, &keys, query);
            hits.iter().filter(|hit| hit.score > 0).take(PER_GROUP).map(|hit| commands[hit.ix].label.as_ref()).collect()
        };
        for query in ["teammate", "Teammates", "collaborate", "collab", "pair", "pair programming", "together"] {
            let found = listed(query);
            assert!(found.contains(&"Start Live Share") && found.contains(&"Join Live Share…"), "{query}: {found:?}");
        }
        // A command whose name has the query stays ahead of them.
        assert_eq!(listed("team").first(), Some(&"Team"));
        assert!(listed("to").iter().all(|label| label.to_lowercase().contains("to")), "{:?}", listed("to"));
        assert_eq!(listed("new terminal").first(), Some(&"New terminal"));
        // Too few letters to mean them.
        for query in ["col", "mu", "pai", "tog"] {
            let found = listed(query);
            assert!(!found.contains(&"Start Live Share") && !found.contains(&"Join Live Share…"), "{query}: {found:?}");
        }
    }

    #[test]
    fn a_sentence_lists_only_the_commands_that_say_it() {
        let commands = actions::commands("in ~", &ThemeKey::dark(), true, true);
        let keys: Vec<String> = commands.iter().map(command_key).collect();
        let saying =
            |query: &str| -> Vec<&str> { commands_saying(&commands, &keys, query).iter().map(|ix| commands[*ix].label.as_ref()).collect() };
        // The words of the Agents page's button.
        assert!(is_sentence("Work with a teammate"));
        assert_eq!(saying("Work with a teammate"), ["Start Live Share", "Join Live Share…"]);
        assert!(saying("work with the parser module").is_empty());
        assert!(saying("fix the failing test").is_empty());
        // Without a project neither can run.
        let closed = actions::commands("in ~", &ThemeKey::dark(), true, false);
        let keys: Vec<String> = closed.iter().map(command_key).collect();
        assert!(commands_saying(&closed, &keys, "work with a teammate").iter().all(|ix| closed[*ix].unavailable.is_none()));
    }

    #[test]
    fn the_dropdown_stays_inside_a_narrow_window() {
        // Wide: centred on the field.
        assert_eq!(left_in(px(720.), px(1440.)), px(720. - 290.));
        // 720 wide, the field right of centre: the right edge keeps 8.
        assert_eq!(left_in(px(440.), px(720.)), px(720. - 580. - 8.));
        // The field near the left: the left edge keeps 8.
        assert_eq!(left_in(px(200.), px(720.)), px(8.));
        // Narrower than the dropdown: it narrows to the window less 8 a side.
        assert_eq!(width_in(px(468.)), px(452.));
        assert_eq!(left_in(px(234.), px(468.)), px(8.));
        assert_eq!(width_in(px(1440.)), WIDTH);
    }

    #[test]
    fn the_file_finder_lists_every_match_and_words_naming_a_file_start_no_task() {
        let mut files: Vec<String> = (0..40).map(|n| format!("crates/c{n}/src/mod.rs")).collect();
        files.push("crates/dove/src/palette/more.rs".into());
        let found = |finder| files_found("mod.rs", &files, Vec::new(), finder).0.len();
        assert_eq!(found(true), 40, "Ctrl P: every mod.rs");
        assert_eq!(found(false), PER_GROUP, "Ctrl K: a few of each kind");
        let by_text = ("notes.md".to_string(), "mod.rs".to_string());
        let (named, texts) = files_found("mod.rs", &files, vec![&by_text], true);
        assert_eq!((named.len(), texts.len()), (40, 1), "a file found by its text still shows");
        // Words that name a file find it, in Ctrl K too.
        assert_eq!(kind_in("palette more rs", false, &files), Kind::Name);
        assert_eq!(kind_in("make tabs remember their scroll position", false, &files), Kind::Sentence);
        // In Ctrl P, words are always a name.
        assert_eq!(kind_in("make tabs remember their scroll position", true, &files), Kind::Name);
        assert!(!names_a_file("  ", &files));
    }

    #[test]
    fn a_prompt_without_ascii_words_names_its_branch_new() {
        assert_eq!(branch_name("исправь баг в парсере"), "task/new");
        assert_eq!(branch_name("修复"), "task/new");
        assert_eq!(branch_name("-- --"), "task/new");
        assert_eq!(branch_name("fix login bug"), "task/login-bug");
    }

    /// The field's input, and the commands the chords ran.
    struct ChordHost {
        palette: Entity<Palette>,
        focus: FocusHandle,
        ran: Rc<std::cell::RefCell<Vec<&'static str>>>,
    }

    impl Render for ChordHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (comment, format, split, shortcuts) = (self.ran.clone(), self.ran.clone(), self.ran.clone(), self.ran.clone());
            div()
                .size_full()
                .track_focus(&self.focus)
                .on_action(move |_: &crate::panes::file::ToggleLineComment, _, _| comment.borrow_mut().push("comment"))
                .on_action(move |_: &crate::panes::file::FormatSelection, _, _| format.borrow_mut().push("format"))
                .on_action(move |_: &actions::SplitDown, _, _| split.borrow_mut().push("split"))
                .on_action(move |_: &actions::OpenKeyboardShortcuts, _, _| shortcuts.borrow_mut().push("shortcuts"))
                .child(self.palette.read(cx).input_element(cx))
        }
    }

    /// Cmd C (Ctrl C off macOS) right after Ctrl K is the line comment, as
    /// the menus print it, though it is also the field's Copy: the chords
    /// come before the field's own keys.
    #[test]
    fn the_chords_after_ctrl_k_come_before_the_fields_own_keys() {
        let cx = gpui_test::TestAppContext::single();
        let ran = Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut host = None;
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(ThemeKey::dark(), cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let palette = cx.new(|cx| Palette::new(WeakEntity::new_invalid(), window, cx));
                let view = cx.new(|cx| ChordHost { palette, focus: cx.focus_handle(), ran: ran.clone() });
                host = Some(view.clone());
                view
            })
            .expect("the test platform opens windows")
        });
        let host = host.expect("the window was built");
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), &cx);
        let secondary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        for (key, command) in [("c", "comment"), ("f", "format"), ("\\", "split"), ("s", "shortcuts")] {
            // Ctrl K opened the field, nothing typed yet.
            cx.update(|window, cx| {
                let (palette, focus) = (host.read(cx).palette.clone(), host.read(cx).focus.clone());
                palette.update(cx, |palette, cx| {
                    palette.open = true;
                    palette.restore_focus = Some(focus);
                    palette.input.read(cx).focus_handle(cx).focus(window, cx);
                });
                window.draw(cx).clear(cx);
            });
            let keys = format!("{secondary}-{key}");
            cx.simulate_keystrokes(&keys);
            cx.run_until_parked();
            assert_eq!(ran.borrow().last().copied(), Some(command), "{keys}");
            assert!(!cx.update(|_, cx| host.read(cx).palette.read(cx).is_open()), "{keys} closed the field");
        }
        assert_eq!(ran.borrow().len(), 4, "each chord ran once");
    }

    /// "in <project> ▾" and its siblings: ↑/↓ move through the open menu,
    /// Enter picks there and the palette stays; a press outside keeps the
    /// prompt for the next Ctrl K.
    #[test]
    fn a_chip_menu_is_picked_with_the_keys_and_a_press_outside_keeps_the_prompt() {
        let cx = gpui_test::TestAppContext::single();
        let mut host = None;
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(ThemeKey::dark(), cx);
            crate::agents::AgentStore::init(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let palette = cx.new(|cx| Palette::new(WeakEntity::new_invalid(), window, cx));
                let view = cx.new(|cx| ChordHost { palette, focus: cx.focus_handle(), ran: Rc::default() });
                host = Some(view.clone());
                view
            })
            .expect("the test platform opens windows")
        });
        let host = host.expect("the window was built");
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), &cx);
        let palette = cx.update(|_, cx| host.read(cx).palette.clone());
        cx.update(|window, cx| {
            palette.update(cx, |palette, cx| {
                palette.open = true;
                palette.input.update(cx, |input, cx| input.set_value("add a PNG export button", window, cx));
                palette.input.read(cx).focus_handle(cx).focus(window, cx);
                // "on <branch> ▾" open, "new branch" chosen.
                palette.chip = Some(Chip::Branch);
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| palette.read(cx).chip_at), Some(1), "↓ moves in the menu, not the list");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let palette = palette.read(cx);
            assert!(!palette.start.new_branch, "Enter picked the lit row");
            assert_eq!(palette.chip, None, "and closed the menu");
            assert!(palette.is_open(), "the palette stays, the prompt with it");
            assert_eq!(palette.input.read(cx).value().as_ref(), "add a PNG export button");
        });
        cx.update(|window, cx| palette.update(cx, |palette, cx| palette.close_outside(window, cx)));
        let context = PaletteContext {
            shell: String::new(),
            nest: false,
            project: false,
            project_name: SharedString::default(),
            symbol_doc: None,
            files: Arc::default(),
            trigrams: None,
            root: PathBuf::new(),
            recent: Vec::new(),
            new_files: HashSet::new(),
            branch: None,
            active: None,
            bookmarks: Vec::new(),
        };
        cx.update(|window, cx| palette.update(cx, |palette, cx| palette.open(PaletteMode::All, context, window, cx)));
        assert_eq!(
            cx.update(|_, cx| palette.read(cx).input.read(cx).value().to_string()),
            "add a PNG export button",
            "Ctrl K opens on the prompt again"
        );
    }

    /// The field and the palette, as the top bar shows them.
    struct PaletteHost {
        palette: Entity<Palette>,
    }

    impl Render for PaletteHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().flex().flex_col().child(self.palette.read(cx).input_element(cx)).child(self.palette.clone())
        }
    }

    /// A click on "in <project>" (or "on", "mode") focuses the chip itself:
    /// the keys still work the menu it opened, through the field.
    #[test]
    fn the_keys_work_a_menu_opened_with_a_click() {
        let cx = gpui_test::TestAppContext::single();
        let mut host = None;
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(ThemeKey::dark(), cx);
            crate::agents::AgentStore::init(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let palette = cx.new(|cx| Palette::new(WeakEntity::new_invalid(), window, cx));
                let view = cx.new(|_| PaletteHost { palette });
                host = Some(view.clone());
                view
            })
            .expect("the test platform opens windows")
        });
        let host = host.expect("the window was built");
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), &cx);
        let palette = cx.update(|_, cx| host.read(cx).palette.clone());
        cx.update(|window, cx| {
            palette.update(cx, |palette, cx| {
                palette.open = true;
                palette.input.update(cx, |input, cx| input.set_value("add a PNG export button", window, cx));
            });
        });
        cx.run_until_parked();
        // What a click on a chip leaves: the chip focused, not the field.
        let elsewhere = cx.update(|_, cx| cx.focus_handle());
        let click = |cx: &mut gpui_test::VisualTestContext, chip: Chip| {
            cx.update(|window, cx| {
                elsewhere.focus(window, cx);
                palette.update(cx, |palette, cx| palette.toggle_chip(chip, window, cx));
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
        };
        let field_focused = |cx: &mut gpui_test::VisualTestContext| {
            cx.update(|window, cx| palette.read(cx).input.read(cx).focus_handle(cx).is_focused(window))
        };
        // "in <project>": the keys are in the field again; Esc closes the
        // list, not the palette.
        click(&mut cx, Chip::Project);
        assert_eq!(cx.update(|_, cx| palette.read(cx).chip), Some(Chip::Project));
        assert!(field_focused(&mut cx), "the keys go to the field after the click");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| palette.read(cx).chip), None, "Esc closed the list");
        assert!(cx.update(|_, cx| palette.read(cx).is_open()), "and only the list");
        // "on <branch>": ↓ and Enter pick, after a click too.
        click(&mut cx, Chip::Branch);
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| palette.read(cx).chip_at), Some(1), "↓ moved in the menu");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let palette = palette.read(cx);
            assert!(!palette.start.new_branch, "Enter picked the lit row");
            assert_eq!(palette.chip, None);
            assert!(palette.is_open());
        });
    }

    #[test]
    fn the_list_leaves_room_for_the_footer_in_a_short_window() {
        assert_eq!(list_max_in(px(900.)), LIST_MAX);
        // The smallest window: 480 less the top bar (40), the footer and
        // padding (48) and the edge (8).
        assert_eq!(list_max_in(px(480.)), px(384.));
    }

    #[test]
    fn the_chosen_row_is_found_again_after_results_come_in() {
        let keys = [Some("Run tests"), None, Some("main.rs"), Some("lib.rs")];
        assert_eq!(kept_at(&keys, Some(&"lib.rs")), Some(3));
        assert_eq!(kept_at(&keys, Some(&"gone.rs")), None);
        assert_eq!(kept_at::<&str>(&keys, None), None);
    }
}
