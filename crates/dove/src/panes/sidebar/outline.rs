//! The sidebar's Outline tab ("Sidebar · Outline"): the symbols of the file
//! in front, from its language server, nested as the code nests them, each
//! with its kind (`fn`, `struct`, `impl`) and, for fields and constants,
//! its type. The file's imports are one row. With Follow cursor on, the
//! symbol the cursor is in is selected; clicking a symbol goes there. A
//! filter narrows the list (keeping what holds a match), and it sorts by
//! position, name or kind. Symbols an agent changed wear its mark ("new"
//! when it added them whole); a test a Tester is running wears the flask.
//! While the server starts, it says so and how far along it is; when it
//! stopped, why, with Restart.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use dove_lsp::lsp_types::SymbolKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    input::{Input, InputEvent, InputState, Rope},
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::parts::{ask_footer, centred_state, primary_button, progress_bar, skeleton_row, state_button};
use crate::{
    kit::{Control as _, Menu, MenuEvent, MenuItem, Role, role_icon, spinner},
    lsp::{
        OutlineSymbol, ServerNow, ServerStatus,
        installs::{self, Job},
    },
    panes::{
        PaneDeps,
        agents_panel::{self, CodeRef},
        file::FilePanel,
        file_icon,
    },
    project::ProjectEvent,
    tasks,
    theme::{Tokens, tokens, with_alpha},
};

/// The Outline's key context.
const CONTEXT: &str = "DoveOutline";

actions!(
    outline,
    [
        /// Ask AI to explain the selected symbol (the footer's button).
        ExplainSymbol
    ]
);

pub fn register(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-i", ExplainSymbol, Some(CONTEXT))]);
}

/// The gap under a row (its height is the theme's `tree_row`).
const ROW_GAP: f32 = 1.;
/// How long after the text stops changing the symbols are asked again.
const REFETCH_AFTER: Duration = Duration::from_millis(500);

/// How a kind's word is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Keyword,
    Type,
    Function,
    Field,
    Number,
    Muted,
}

/// A kind in a word as the outline prints it (`fn`, `struct`, `impl`) and
/// its colour. `rust` names Rust's own things (`trait`, `impl`).
pub fn kind_word(kind: SymbolKind, rust: bool) -> (&'static str, Hue) {
    match kind {
        SymbolKind::FUNCTION | SymbolKind::METHOD | SymbolKind::CONSTRUCTOR => ("fn", Hue::Function),
        SymbolKind::STRUCT => ("struct", Hue::Type),
        SymbolKind::CLASS => ("class", Hue::Type),
        SymbolKind::ENUM => ("enum", Hue::Type),
        SymbolKind::INTERFACE => (if rust { "trait" } else { "type" }, Hue::Type),
        SymbolKind::TYPE_PARAMETER => ("type", Hue::Type),
        SymbolKind::FIELD => ("field", Hue::Field),
        SymbolKind::PROPERTY => ("prop", Hue::Field),
        SymbolKind::KEY => ("key", Hue::Field),
        SymbolKind::ENUM_MEMBER => (if rust { "variant" } else { "member" }, Hue::Field),
        SymbolKind::CONSTANT => ("const", Hue::Number),
        SymbolKind::VARIABLE => (if rust { "static" } else { "var" }, Hue::Number),
        SymbolKind::MODULE | SymbolKind::NAMESPACE | SymbolKind::PACKAGE => ("mod", Hue::Keyword),
        SymbolKind::OBJECT => (if rust { "impl" } else { "object" }, Hue::Keyword),
        SymbolKind::OPERATOR => ("op", Hue::Keyword),
        SymbolKind::EVENT => ("event", Hue::Keyword),
        _ => ("value", Hue::Muted),
    }
}

/// A symbol's name as its row shows it, after its kind word: rust-analyzer
/// names an impl "impl GutterWatcher", and the row already says `impl`.
pub fn shown_name<'a>(word: &str, name: &'a str) -> &'a str {
    match name.strip_prefix(word).and_then(|rest| rest.strip_prefix(' ')) {
        Some(rest) if word == "impl" && !rest.is_empty() => rest,
        _ => name,
    }
}

/// Whether a kind's detail is shown after its name: a field's or a
/// constant's type, not a function's whole signature.
fn shows_detail(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::FIELD | SymbolKind::PROPERTY | SymbolKind::CONSTANT | SymbolKind::VARIABLE | SymbolKind::ENUM_MEMBER | SymbolKind::KEY
    )
}

/// The file's top-level import statements: how many, and the 0-based line
/// of the first. `None` when it has none or its language isn't known.
pub fn imports(text: &str, path: &Path) -> Option<(usize, u32)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let starts: &[&str] = match ext.as_str() {
        "rs" => &["use ", "pub use ", "pub(crate) use ", "pub(super) use "],
        "py" | "pyi" => &["import ", "from "],
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => &["import "],
        "java" | "kt" | "kts" | "scala" | "swift" | "dart" => &["import "],
        "cs" => &["using "],
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "m" | "mm" => &["#include", "#import"],
        "go" => &["import "],
        _ => return None,
    };
    let mut count = 0;
    let mut first = None;
    let mut in_go_block = false;
    for (ix, line) in text.lines().enumerate() {
        if in_go_block {
            let trimmed = line.trim();
            if trimmed.starts_with(')') {
                in_go_block = false;
            } else if !trimmed.is_empty() && !trimmed.starts_with("//") {
                count += 1;
            }
            continue;
        }
        if starts.iter().any(|start| line.starts_with(start)) {
            first.get_or_insert(ix as u32);
            if ext == "go" && line.trim_end().ends_with('(') {
                in_go_block = true;
            } else {
                count += 1;
            }
        }
    }
    first.filter(|_| count > 0).map(|first| (count, first))
}

/// How a level's symbols are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Position,
    Name,
    Kind,
}

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Sort::Position => "By position",
            Sort::Name => "By name",
            Sort::Kind => "By kind",
        }
    }
}

/// A shown symbol: where it is in the tree (indices of each level, in the
/// server's order), how deep, and whether it can open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub path: Vec<usize>,
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
}

fn kind_rank(kind: SymbolKind) -> u8 {
    match kind {
        SymbolKind::MODULE | SymbolKind::NAMESPACE | SymbolKind::PACKAGE => 0,
        SymbolKind::STRUCT | SymbolKind::CLASS | SymbolKind::ENUM | SymbolKind::INTERFACE => 1,
        SymbolKind::OBJECT => 2,
        SymbolKind::CONSTANT | SymbolKind::VARIABLE => 3,
        SymbolKind::FUNCTION | SymbolKind::METHOD | SymbolKind::CONSTRUCTOR => 4,
        _ => 5,
    }
}

/// The rows of `symbols`: each level in `sort`'s order, closed symbols'
/// children left out, and with a `filter` only the symbols whose name has
/// it and those holding one (all open).
pub fn rows(symbols: &[OutlineSymbol], collapsed: &HashSet<Vec<usize>>, filter: &str, sort: Sort) -> Vec<Row> {
    let filter = filter.trim().to_lowercase();
    let mut out = Vec::new();
    let mut path = Vec::new();
    push_rows(symbols, collapsed, &filter, sort, 0, &mut path, &mut out);
    out
}

fn matches(symbol: &OutlineSymbol, filter: &str) -> bool {
    symbol.name.to_lowercase().contains(filter) || symbol.children.iter().any(|child| matches(child, filter))
}

fn push_rows(
    level: &[OutlineSymbol],
    collapsed: &HashSet<Vec<usize>>,
    filter: &str,
    sort: Sort,
    depth: usize,
    path: &mut Vec<usize>,
    out: &mut Vec<Row>,
) {
    let mut order: Vec<usize> = (0..level.len()).collect();
    match sort {
        Sort::Position => order.sort_by_key(|&ix| (level[ix].lines.0, ix)),
        Sort::Name => order.sort_by_cached_key(|&ix| (level[ix].name.to_lowercase(), ix)),
        Sort::Kind => order.sort_by_key(|&ix| (kind_rank(level[ix].kind), level[ix].lines.0, ix)),
    }
    for ix in order {
        let symbol = &level[ix];
        if !filter.is_empty() && !matches(symbol, filter) {
            continue;
        }
        path.push(ix);
        let has_children = !symbol.children.is_empty();
        let expanded = has_children && (!filter.is_empty() || !collapsed.contains(path));
        out.push(Row { path: path.clone(), depth, has_children, expanded });
        if expanded {
            push_rows(&symbol.children, collapsed, filter, sort, depth + 1, path, out);
        }
        path.pop();
    }
}

/// Who the symbol at `path` is, step by step from the top: its name, its
/// kind and how many siblings before it have both.
type SymbolKey = Vec<(String, SymbolKind, usize)>;

fn key_at(symbols: &[OutlineSymbol], path: &[usize]) -> Option<SymbolKey> {
    let mut level = symbols;
    let mut key = Vec::new();
    for &ix in path {
        let symbol = level.get(ix)?;
        let nth = level[..ix].iter().filter(|other| other.name == symbol.name && other.kind == symbol.kind).count();
        key.push((symbol.name.clone(), symbol.kind, nth));
        level = &symbol.children;
    }
    Some(key)
}

fn path_of(symbols: &[OutlineSymbol], key: &SymbolKey) -> Option<Vec<usize>> {
    let mut level = symbols;
    let mut path = Vec::new();
    for (name, kind, nth) in key {
        let ix = level.iter().enumerate().filter(|(_, symbol)| symbol.name == *name && symbol.kind == *kind).nth(*nth)?.0;
        path.push(ix);
        level = &level[ix].children;
    }
    Some(path)
}

/// `paths` of `old` symbols as paths of the same symbols in `new`, so a
/// closed symbol stays closed when an edit moves it.
pub fn same_symbols(old: &[OutlineSymbol], paths: &HashSet<Vec<usize>>, new: &[OutlineSymbol]) -> HashSet<Vec<usize>> {
    paths.iter().filter_map(|path| key_at(old, path)).filter_map(|key| path_of(new, &key)).collect()
}

/// The symbol at `path`.
pub fn symbol_at<'a>(symbols: &'a [OutlineSymbol], path: &[usize]) -> Option<&'a OutlineSymbol> {
    let (first, rest) = path.split_first()?;
    let mut node = symbols.get(*first)?;
    for &ix in rest {
        node = node.children.get(ix)?;
    }
    Some(node)
}

/// The innermost symbol whose lines hold 0-based `line`.
pub fn at_line(symbols: &[OutlineSymbol], line: u32) -> Option<Vec<usize>> {
    let mut path = Vec::new();
    let mut level = symbols;
    while let Some(ix) = level.iter().position(|symbol| symbol.lines.0 <= line && line <= symbol.lines.1) {
        path.push(ix);
        level = &level[ix].children;
    }
    (!path.is_empty()).then_some(path)
}

/// The symbols an agent's change touched: the innermost holding a changed
/// line (0-based ranges in the current text), and whether a whole symbol
/// was added (it lies inside one of `added`).
pub fn touched(symbols: &[OutlineSymbol], changed: &[Range<u32>], added: &[Range<u32>]) -> HashMap<Vec<usize>, bool> {
    let mut found = HashMap::new();
    let mut path = Vec::new();
    touch(symbols, changed, added, &mut path, &mut found);
    found
}

fn overlaps(lines: (u32, u32), range: &Range<u32>) -> bool {
    range.start <= lines.1 && lines.0 < range.end
}

fn touch(
    level: &[OutlineSymbol],
    changed: &[Range<u32>],
    added: &[Range<u32>],
    path: &mut Vec<usize>,
    found: &mut HashMap<Vec<usize>, bool>,
) {
    for (ix, symbol) in level.iter().enumerate() {
        if !changed.iter().any(|range| overlaps(symbol.lines, range)) {
            continue;
        }
        path.push(ix);
        let inner = symbol.children.iter().any(|child| changed.iter().any(|range| overlaps(child.lines, range)));
        if inner {
            touch(&symbol.children, changed, added, path, found);
        } else {
            let new = added.iter().any(|range| range.start <= symbol.lines.0 && symbol.lines.1 < range.end);
            found.insert(path.clone(), new);
        }
        path.pop();
    }
}

/// How far along a server's work report is ("Indexing: 412/680 (dove_git)",
/// "Loading 60%"): 0..=1, when it says.
pub fn work_done(work: &str) -> Option<f32> {
    if let Some(percent) = work.split_whitespace().rev().find_map(|word| word.strip_suffix('%')?.parse::<f32>().ok()) {
        return Some((percent / 100.).clamp(0., 1.));
    }
    work.split(|c: char| c.is_whitespace() || c == ':' || c == '(').find_map(|word| {
        let (done, all) = word.split_once('/')?;
        let (done, all) = (done.parse::<f32>().ok()?, all.parse::<f32>().ok()?);
        (all > 0.).then(|| (done / all).clamp(0., 1.))
    })
}

/// `relative`'s folder as a row's muted detail: its last two folders
/// ("crates/dove-git/src/gutter.rs" → "dove-git/src").
pub fn short_dir(relative: &str) -> String {
    let Some((dir, _)) = relative.rsplit_once('/') else {
        return String::new();
    };
    match dir.rsplit_once('/') {
        Some((rest, last)) => match rest.rsplit_once('/') {
            Some((_, second)) => format!("{second}/{last}"),
            None => format!("{rest}/{last}"),
        },
        None => dir.to_string(),
    }
}

/// What the Outline shows instead of symbols.
#[derive(Clone, Debug, PartialEq)]
enum Status {
    /// No file in front.
    NoFile,
    /// The file's language has no server.
    NoServer,
    /// The server is starting (or still loading the project).
    Starting(ServerNow),
    /// The server isn't installed: Install.
    Missing(ServerNow),
    /// The server is switched off in Settings.
    Off(ServerNow),
    /// The server stopped or failed.
    Stopped(ServerNow),
    /// Asking for the first time.
    Loading,
    Ready,
}

/// A symbol's agent mark: the agent's role, and whether it added it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SymbolMark {
    role: Role,
    new: bool,
}

pub struct OutlineView {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    filter: Entity<InputState>,
    file: Option<WeakEntity<FilePanel>>,
    path: PathBuf,
    symbols: Vec<OutlineSymbol>,
    imports: Option<(usize, u32)>,
    status: Status,
    rows: Vec<Row>,
    collapsed: HashSet<Vec<usize>>,
    sort: Sort,
    follow: bool,
    /// The symbol the cursor is in, or the one clicked.
    current: Option<Vec<usize>>,
    /// The imports row is the current one.
    imports_current: bool,
    marks: HashMap<Vec<usize>, SymbolMark>,
    testing: HashSet<Vec<usize>>,
    scroll: UniformListScrollHandle,
    /// The text the symbols are for (a copy of the editor's rope shares
    /// its memory), to ask again when it changes.
    text: Rope,
    last_cursor: Option<(u32, u32)>,
    fetch_task: Option<Task<()>>,
    menu: Option<(Entity<Menu>, Subscription)>,
    /// Since when the server has been starting, and its name.
    starting_since: Option<(Instant, &'static str)>,
    /// How long servers took to start on each project, in seconds
    /// ([`START_TIMES`]), for "About 20 s on this project".
    start_times: HashMap<String, u64>,
    _file_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for OutlineView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl OutlineView {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter symbols"));
        let mut subscriptions = vec![
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.rebuild(cx);
                }
            }),
            cx.subscribe(&deps.project, |this, _, event: &ProjectEvent, cx| {
                if matches!(event, ProjectEvent::Tick) {
                    this.track(cx);
                    this.refresh_server(cx);
                }
            }),
        ];
        if let Some(workspace) = deps.workspace.upgrade() {
            subscriptions.push(cx.observe(&workspace, |this, _, cx| this.track(cx)));
        }
        let store = crate::agents::AgentStore::global(cx);
        subscriptions.push(cx.observe(&store, |this, _, cx| this.compute_marks(cx)));
        // An install started here (or anywhere) reports its progress.
        let installs = installs::installs(cx);
        subscriptions.push(cx.observe(&installs, |this, _, cx| {
            if matches!(this.status, Status::Missing(_)) {
                this.fetch(Duration::ZERO, cx);
                cx.notify();
            }
        }));
        let this = Self {
            deps,
            focus_handle: cx.focus_handle(),
            filter,
            file: None,
            path: PathBuf::new(),
            symbols: Vec::new(),
            imports: None,
            status: Status::NoFile,
            rows: Vec::new(),
            collapsed: HashSet::new(),
            sort: Sort::Position,
            follow: true,
            current: None,
            imports_current: false,
            marks: HashMap::new(),
            testing: HashSet::new(),
            scroll: UniformListScrollHandle::new(),
            text: Rope::new(),
            last_cursor: None,
            fetch_task: None,
            menu: None,
            starting_since: None,
            start_times: load_start_times(),
            _file_subscription: None,
            _subscriptions: subscriptions,
        };
        // The workspace may be mid-update while it builds the sidebar: read
        // the file in front once it is done.
        cx.defer_in(window, |this, _, cx| this.track(cx));
        this
    }

    fn active_file(&self, cx: &App) -> Option<Entity<FilePanel>> {
        self.deps.workspace.upgrade()?.read(cx).active_file()
    }

    /// Follow the file in front: a new one is asked for its symbols; the
    /// same one is asked again when its text changed.
    fn track(&mut self, cx: &mut Context<Self>) {
        let active = self.active_file(cx);
        let same = match (&active, self.file.as_ref().and_then(WeakEntity::upgrade)) {
            (Some(active), Some(shown)) => active.entity_id() == shown.entity_id(),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.symbols.clear();
            self.collapsed.clear();
            self.current = None;
            self.marks.clear();
            self.text = Rope::new();
            self.last_cursor = None;
            self.file = active.as_ref().map(Entity::downgrade);
            self._file_subscription = active.as_ref().map(|file| {
                let editor = file.read(cx).editor().clone();
                cx.observe(&editor, |this, _, cx| this.editor_changed(cx))
            });
            self.status = if active.is_some() { Status::Loading } else { Status::NoFile };
            self.rebuild(cx);
        }
        let Some(file) = active else {
            return;
        };
        self.path = file.read(cx).path().to_path_buf();
        // Compared, not copied and hashed: this runs every 2 s and on every
        // workspace notification.
        let text = file.read(cx).editor().read(cx).text().clone();
        // A slow answer is waited for, not asked for again on every tick.
        // Terminal non-ready states (NoServer, Off, Missing, Stopped) are not
        // re-fetched on every 2s tick or workspace notify; LSP store changes
        // trigger `refresh_server` when a server starts or becomes available.
        let retryable = matches!(self.status, Status::Loading | Status::Starting(_));
        if text != self.text || (retryable && self.fetch_task.is_none()) {
            self.text = text;
            self.fetch(Duration::ZERO, cx);
        }
    }

    /// The editor in front changed: the cursor moved (follow it) or the text
    /// changed (ask again soon); a caret blink changes neither.
    fn editor_changed(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.file.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let cursor = file.read(cx).cursor(cx);
        if self.last_cursor != Some(cursor) {
            self.last_cursor = Some(cursor);
            if self.follow {
                self.follow_line(cursor.0.saturating_sub(1), cx);
            }
        }
        if self.fetch_task.is_none() && *file.read(cx).editor().read(cx).text() != self.text {
            self.fetch(REFETCH_AFTER, cx);
        }
    }

    /// Select the symbol 0-based `line` is in.
    fn follow_line(&mut self, line: u32, cx: &mut Context<Self>) {
        let at = at_line(&self.symbols, line);
        let in_imports = at.is_none()
            && self.imports.is_some_and(|(_, first)| line >= first && line < first + 40)
            && self.symbols.iter().all(|symbol| symbol.lines.0 > line);
        if at == self.current && in_imports == self.imports_current {
            return;
        }
        // Open what holds it.
        if let Some(path) = &at {
            for depth in 1..path.len() {
                self.collapsed.remove(&path[..depth]);
            }
        }
        self.current = at;
        self.imports_current = in_imports;
        self.rebuild(cx);
        if let Some(ix) = self.current_row() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    /// The row of the current symbol (the imports row counts first).
    fn current_row(&self) -> Option<usize> {
        let offset = usize::from(self.imports.is_some());
        if self.imports_current {
            return Some(0);
        }
        let current = self.current.as_ref()?;
        self.rows.iter().position(|row| &row.path == current).map(|ix| ix + offset)
    }

    /// Ask the server for the symbols after `delay`.
    fn fetch(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(file) = self.file.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        self.fetch_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let request = this.update(cx, |this, cx| {
                let server = file.read(cx).language_server();
                this.text = file.read(cx).editor().read(cx).text().clone();
                let text = this.text.to_string();
                this.imports = imports(&text, file.read(cx).path());
                let Some(server) = server else {
                    this.status = Status::NoServer;
                    this.rebuild(cx);
                    return None;
                };
                match server.server_now(cx) {
                    Some(now) if matches!(now.status, ServerStatus::Failed(_) | ServerStatus::Stopped) => {
                        this.status = Status::Stopped(now);
                        this.rebuild(cx);
                        None
                    }
                    Some(now) if now.status == ServerStatus::Missing => {
                        this.status = Status::Missing(now);
                        this.rebuild(cx);
                        None
                    }
                    Some(now) if now.status == ServerStatus::Disabled => {
                        this.status = Status::Off(now);
                        this.rebuild(cx);
                        None
                    }
                    Some(now) if now.status != ServerStatus::Running => {
                        if this.symbols.is_empty() {
                            this.status = Status::Starting(now);
                        }
                        this.rebuild(cx);
                        None
                    }
                    _ => Some((server.outline(cx), server.server_now(cx))),
                }
            });
            let Ok(Some((request, now))) = request else {
                let _ = this.update(cx, |this, _| this.fetch_task = None);
                return;
            };
            let result = request.await;
            let _ = this.update(cx, |this, cx| {
                this.fetch_task = None;
                match result {
                    Ok(symbols) => {
                        // A server still loading the project answers with
                        // nothing at first.
                        if symbols.is_empty() && now.as_ref().is_some_and(|now| now.loading) && this.imports.is_none() {
                            this.status = Status::Starting(now.expect("checked"));
                        } else {
                            this.collapsed = same_symbols(&this.symbols, &this.collapsed, &symbols);
                            this.symbols = symbols;
                            this.status = Status::Ready;
                        }
                    }
                    Err(_) if this.status == Status::Ready => {}
                    Err(_) => this.status = Status::Loading,
                }
                if let Some(cursor) = this.last_cursor.filter(|_| this.follow) {
                    this.current = at_line(&this.symbols, cursor.0.saturating_sub(1));
                }
                this.compute_marks(cx);
                this.rebuild(cx);
            });
        }));
    }

    /// A starting or stopped server's state, read again on the tick.
    fn refresh_server(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Starting(_) | Status::Missing(_) | Status::Stopped(_) | Status::Loading)
            && self.fetch_task.is_none()
        {
            self.fetch(Duration::ZERO, cx);
        }
    }

    /// Which symbols agents changed, and which tests a Tester runs.
    fn compute_marks(&mut self, cx: &mut Context<Self>) {
        self.marks.clear();
        self.testing.clear();
        if self.symbols.is_empty() || self.path.as_os_str().is_empty() {
            return;
        }
        let path = self.path.clone();
        for mark in tasks::file_marks(cx).into_iter().filter(|mark| mark.path == path) {
            if !mark.changed {
                continue;
            }
            let set = tasks::change_set(&mark.session, cx);
            let Some(id) = set.read(cx).files().iter().find(|file| file.new_path.as_ref() == Some(&path)).map(|file| file.id) else {
                continue;
            };
            let texts = set.read(cx).texts(id).map(|texts| (texts.old.clone(), texts.new.clone()));
            let Some((old, new)) = texts else {
                // Read them, then come back.
                let load = set.update(cx, |set, cx| set.load_texts(id, cx));
                cx.spawn(async move |this, cx| {
                    let _ = load.await;
                    let _ = this.update(cx, |this, cx| {
                        this.compute_marks(cx);
                        cx.notify();
                    });
                })
                .detach();
                continue;
            };
            let text = |side: &crate::changes::SideText| match side {
                crate::changes::SideText::Text(text) => Some(text.clone()),
                _ => None,
            };
            let Some(new) = text(&new) else {
                continue;
            };
            let old = text(&old).unwrap_or_default();
            let diff = dove_diff::Diff::new(&old, &new, &dove_diff::DiffOptions::default());
            let mut changed = Vec::new();
            let mut added = Vec::new();
            for block in diff.blocks() {
                let lines = block.new.start as u32..block.new.end.max(block.new.start + 1) as u32;
                if block.old.is_empty() && !block.new.is_empty() {
                    added.push(lines.clone());
                }
                changed.push(lines);
            }
            for (symbol, new) in touched(&self.symbols, &changed, &added) {
                self.marks.entry(symbol).or_insert(SymbolMark { role: mark.role, new });
            }
        }
        // Tests a working Tester names.
        let store = crate::agents::AgentStore::read_global(cx);
        let activities: Vec<String> = store
            .sessions()
            .iter()
            .flat_map(|session| session.read(cx).subagents().iter())
            .filter(|agent| {
                Role::of_agent(agent.agent.as_deref().unwrap_or("worker")) == Role::Tester
                    && matches!(agent.status, dove_agents::Status::Working)
            })
            .filter_map(|agent| agent.activity.clone())
            .collect();
        if !activities.is_empty() {
            let mut path = Vec::new();
            find_tests(&self.symbols, &activities, &mut path, &mut self.testing);
        }
        cx.notify();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.read(cx).value().to_string();
        self.rows = rows(&self.symbols, &self.collapsed, &filter, self.sort);
        self.time_start(cx);
        cx.notify();
    }

    /// Time the server's start: from when it is first seen starting to the
    /// first symbols, kept for the next start's estimate.
    fn time_start(&mut self, cx: &App) {
        match &self.status {
            Status::Starting(now) => {
                self.starting_since.get_or_insert((Instant::now(), now.name));
            }
            Status::Ready => {
                if let Some((since, name)) = self.starting_since.take() {
                    let key = start_key(name, self.deps.project.read(cx).root());
                    self.start_times.insert(key, since.elapsed().as_secs().max(1));
                    save_start_times(&self.start_times);
                }
            }
            Status::Stopped(_) | Status::Missing(_) | Status::Off(_) | Status::NoFile | Status::NoServer => self.starting_since = None,
            Status::Loading => {}
        }
    }

    fn toggle(&mut self, path: &[usize], cx: &mut Context<Self>) {
        if !self.collapsed.remove(path) {
            self.collapsed.insert(path.to_vec());
        }
        self.rebuild(cx);
    }

    /// Go to the symbol at `path` in the editor.
    fn go_to(&mut self, path: &[usize], window: &mut Window, cx: &mut Context<Self>) {
        let Some(symbol) = symbol_at(&self.symbols, path) else {
            return;
        };
        self.current = Some(path.to_vec());
        self.imports_current = false;
        let (line, col) = symbol.name_at;
        self.goto_line(line, col, window, cx);
    }

    fn goto_line(&mut self, line: u32, col: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.file.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        self.last_cursor = Some((line + 1, col + 1));
        file.update(cx, |file, cx| file.goto(line + 1, col + 1, window, cx));
        cx.notify();
    }

    /// Write what the file's server wrote to stderr into
    /// `<data>/dove/server-logs/<server>.log` and open it.
    fn show_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.file.as_ref().and_then(WeakEntity::upgrade).and_then(|file| file.read(cx).language_server()) else {
            return;
        };
        let name = server.server_now(cx).map_or("language-server", |now| now.name);
        let lines = server.server_log(cx);
        let dir = dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join("server-logs");
        let path = dir.join(format!("{name}.log"));
        let text = if lines.is_empty() { format!("{name} wrote nothing to its log.\n") } else { lines.join("\n") + "\n" };
        if let Err(err) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, text)) {
            crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, format!("Couldn't write the log: {err}"));
            return;
        }
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
        });
    }

    /// Ask AI to explain the current symbol (or the file).
    fn explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file.is_none() {
            return;
        }
        let rust = self.path.extension().is_some_and(|ext| ext == "rs");
        let name = self.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let (prompt, lines) = match self.current.as_ref().and_then(|path| symbol_at(&self.symbols, path)) {
            Some(symbol) => (
                format!("Explain {} `{}` in {name}: what it does, why, and what calls it.", kind_word(symbol.kind, rust).0, symbol.name),
                Some((symbol.lines.0 + 1, symbol.lines.1 + 1)),
            ),
            None => (format!("Explain {name}: what it does and its main parts."), None),
        };
        agents_panel::ask(prompt, Some(CodeRef { path: self.path.clone(), lines, text: None }), window, cx);
    }

    fn open_sort_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let items = [Sort::Position, Sort::Name, Sort::Kind]
            .into_iter()
            .map(|sort| {
                let this = this.clone();
                MenuItem::new(sort.label()).check_icon(self.sort == sort).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.sort = sort;
                        this.rebuild(cx);
                    });
                })
            })
            .collect();
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopLeft, window, cx).width(180.));
        let subscription = cx.subscribe(&menu, |this, _, event: &MenuEvent, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    /// The rows and the current symbol, for the automation's `state`.
    #[cfg(automation)]
    pub(crate) fn automation_state(&self) -> serde_json::Value {
        let rows: Vec<serde_json::Value> = self
            .rows
            .iter()
            .filter_map(|row| {
                let symbol = symbol_at(&self.symbols, &row.path)?;
                Some(serde_json::json!({
                    "name": symbol.name,
                    "kind": kind_word(symbol.kind, true).0,
                    "depth": row.depth,
                    "mark": self.marks.get(&row.path).map(|mark| if mark.new { "new" } else { mark.role.label() }),
                }))
            })
            .collect();
        let status = match &self.status {
            Status::NoFile => "no file",
            Status::NoServer => "no server",
            Status::Starting(_) => "starting",
            Status::Missing(_) => "missing",
            Status::Off(_) => "off",
            Status::Stopped(_) => "stopped",
            Status::Loading => "loading",
            Status::Ready => "ready",
        };
        serde_json::json!({
            "status": status,
            "work": match &self.status {
                Status::Starting(now) => now.work.first().cloned(),
                _ => None,
            },
            "file": self.path,
            "rows": rows,
            "imports": self.imports.map(|(count, _)| count),
            "current": self.current.as_ref().and_then(|path| symbol_at(&self.symbols, path)).map(|symbol| symbol.name.clone()),
            "follow": self.follow,
        })
    }

    fn render_row(&self, ix: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let rust = self.path.extension().is_some_and(|ext| ext == "rs");
        let offset = usize::from(self.imports.is_some());
        if let Some((count, first)) = self.imports.filter(|_| ix == 0) {
            let current = self.imports_current;
            return row_frame(("outline-imports", 0), 0, current, t)
                .control(accesskit::Role::TreeItem, format!("{count} imports"), t)
                .aria_selected(current)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.imports_current = true;
                    this.current = None;
                    this.goto_line(first, 0, window, cx);
                }))
                .child(div().flex_none().w(px(12.)))
                .child(kind_cell(if rust { "use" } else { "import" }, t.text_muted, t))
                .child(name_cell("imports".into(), current, t))
                .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(count.to_string()))
                .into_any_element();
        }
        let Some(row) = self.rows.get(ix - offset) else {
            return div().into_any_element();
        };
        let Some(symbol) = symbol_at(&self.symbols, &row.path) else {
            return div().into_any_element();
        };
        let current = self.current.as_ref() == Some(&row.path);
        let (word, hue) = kind_word(symbol.kind, rust);
        let color = match hue {
            Hue::Keyword => t.syntax.keyword,
            Hue::Type => t.syntax.type_,
            Hue::Function => t.syntax.function,
            Hue::Field => t.code_text,
            Hue::Number => t.syntax.number,
            Hue::Muted => t.text_muted,
        };
        let mark = self.marks.get(&row.path).copied();
        let testing = self.testing.contains(&row.path);
        let (go, fold) = (row.path.clone(), row.path.clone());
        row_frame(("outline-row", ix), row.depth, current, t)
            .control(accesskit::Role::TreeItem, format!("{word} {}", shown_name(word, &symbol.name)), t)
            .aria_selected(current)
            .aria_level(row.depth + 1)
            .when(row.has_children, |this| this.aria_expanded(row.expanded))
            .on_click(cx.listener(move |this, _, window, cx| this.go_to(&go, window, cx)))
            .child(if row.has_children {
                div()
                    .id(("outline-fold", ix))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(12.))
                    .child(
                        Icon::new(if row.expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(px(12.))
                            .text_color(t.text_muted),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle(&fold, cx);
                        cx.stop_propagation();
                    }))
                    .into_any_element()
            } else {
                div().flex_none().w(px(12.)).into_any_element()
            })
            .child(kind_cell(word, color, t))
            .child(name_cell(shown_name(word, &symbol.name).to_owned().into(), current, t))
            .when_some(symbol.detail.clone().filter(|_| shows_detail(symbol.kind)), |this, detail| {
                this.child(div().flex_shrink(1.).min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail))
            })
            .child(div().flex_1())
            .when_some(mark, |this, mark| {
                this.child(role_icon(mark.role, 13., t))
                    .when(mark.new, |this| this.child(div().flex_none().text_size(px(11.)).text_color(t.green).child("new")))
            })
            .when(testing && mark.is_none(), |this| this.child(role_icon(Role::Tester, 15., t)))
            .into_any_element()
    }

    fn render_state(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.status {
            Status::Ready => None,
            Status::NoFile => Some(
                centred_state(
                    Icon::new(IconName::ListTree).size(px(14.)).text_color(t.text_secondary).into_any_element(),
                    "No file open",
                    "Open a file to see its symbols here.",
                    Vec::new(),
                    t,
                )
                .into_any_element(),
            ),
            Status::NoServer => Some(
                centred_state(
                    Icon::new(IconName::ListTree).size(px(14.)).text_color(t.text_secondary).into_any_element(),
                    "No outline for this file",
                    "Its language has no language server in dove, so its symbols aren't known.",
                    Vec::new(),
                    t,
                )
                .into_any_element(),
            ),
            Status::Loading => Some(self.render_skeleton(t, cx).into_any_element()),
            Status::Starting(now) => {
                let work = now.work.first().cloned();
                let done = work.as_deref().and_then(work_done);
                let mut below = Vec::new();
                if let Some(work) = work {
                    below.push(
                        v_flex()
                            .w(px(200.))
                            .gap(px(5.))
                            .when_some(done, |this, done| this.child(progress_bar(done, 3., true, t)))
                            .child(div().w_full().text_center().truncate().text_size(px(11.5)).text_color(t.text_muted).child(work))
                            .into_any_element(),
                    );
                }
                Some(
                    v_flex()
                        .child(
                            centred_state(
                                spinner(13., t.text_secondary).into_any_element(),
                                format!("Starting {}", now.name),
                                starting_text(self.start_times.get(&start_key(now.name, self.deps.project.read(cx).root())).copied()),
                                below,
                                t,
                            )
                            .pt(px(24.))
                            .pb(px(14.)),
                        )
                        .child(self.render_skeleton(t, cx))
                        .into_any_element(),
                )
            }
            Status::Missing(now) => Some(self.render_missing(now, t, cx)),
            Status::Off(now) => Some(
                centred_state(
                    Icon::new(IconName::ListTree).size(px(14.)).text_color(t.text_secondary).into_any_element(),
                    format!("{} is off", now.name),
                    "It's switched off in Settings › Toolchains, so this file's symbols aren't known.",
                    vec![
                        state_button("outline-toolchains", None, "Toolchains", t, |_, window, cx| {
                            window.dispatch_action(Box::new(crate::actions::OpenToolchainsSettings), cx);
                        })
                        .into_any_element(),
                    ],
                    t,
                )
                .into_any_element(),
            ),
            Status::Stopped(now) => Some(self.render_stopped(now, t, cx).into_any_element()),
        }
    }

    fn render_skeleton(&self, t: &Tokens, cx: &App) -> Div {
        let widths = [110., 150., 90., 130., 70.];
        v_flex().children(
            widths
                .into_iter()
                .enumerate()
                .map(|(ix, width)| skeleton_row(("outline-skeleton", ix), if ix % 2 == 0 { 12. } else { 26. }, width, 0x0f, t, cx)),
        )
    }

    /// The server isn't installed: Install puts it in dove's own folder (as
    /// the file's install bar and Settings › Toolchains do), then shows how
    /// far along it is with Cancel, or why it failed with Retry. When dove
    /// can't install it: why, and where to get what it needs.
    fn render_missing(&self, now: &ServerNow, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let name = now.name;
        let icon = |icon: IconName, color: Hsla| Icon::new(icon).size(px(14.)).text_color(color).into_any_element();
        let missing = self
            .file
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|file| file.read(cx).language_server())
            .and_then(|server| server.missing(cx));
        let Some(missing) = missing else {
            return centred_state(
                icon(IconName::PackagePlus, t.text_secondary),
                format!("{name} isn't installed"),
                "The outline needs it.",
                Vec::new(),
                t,
            )
            .into_any_element();
        };
        let folder = installs::folder(missing.server).to_owned();
        let job = installs::installs(cx).read(cx).job(&folder).map(|job| match job {
            Job::Running { verb, progress, .. } => Ok((*verb, progress.message.clone(), progress.fraction)),
            Job::Failed { reason, .. } => Err(reason.lines().next().unwrap_or_default().trim_end_matches('.').to_owned()),
        });
        let server = missing.server;
        let install = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            installs::installs(cx).update(cx, |installs, cx| installs.install(server, cx));
        };
        let toolchains = |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            window.dispatch_action(Box::new(crate::actions::OpenToolchainsSettings), cx);
        };
        let state = match job {
            Some(Ok((verb, message, fraction))) => centred_state(
                spinner(13., t.text_secondary).into_any_element(),
                format!("{verb} {name}"),
                "The outline appears once it has started.",
                vec![
                    v_flex()
                        .w(px(200.))
                        .gap(px(5.))
                        .items_center()
                        .when_some(fraction, |this, done| this.child(progress_bar(done, 3., true, t)))
                        .child(div().w_full().text_center().truncate().text_size(px(11.5)).text_color(t.text_muted).child(message))
                        .into_any_element(),
                    state_button("outline-install-cancel", None, "Cancel", t, move |_, _, cx| {
                        installs::installs(cx).update(cx, |installs, cx| installs.cancel(&folder, cx));
                    })
                    .into_any_element(),
                ],
                t,
            ),
            Some(Err(reason)) => centred_state(
                icon(IconName::TriangleAlert, t.red),
                format!("Couldn't install {name}"),
                format!("{reason}."),
                vec![primary_button("outline-install-retry", "Retry", t, install).into_any_element()],
                t,
            ),
            None => {
                let (body, buttons) = match &missing.offer {
                    Ok(plan) => (
                        if plan.installs_node() {
                            "The outline needs it. dove installs it into its own folder, with Node.js."
                        } else {
                            "The outline needs it. dove installs it into its own folder."
                        }
                        .to_owned(),
                        vec![primary_button("outline-install", "Install", t, install).into_any_element()],
                    ),
                    Err(dove_lsp::install::Blocked::Needs(toolchain)) => {
                        let url = toolchain.url();
                        (
                            format!("The outline needs it, and installing it needs {}, which isn't installed.", toolchain.name()),
                            vec![
                                primary_button("outline-install-get", "Get it", t, move |_, _, cx| cx.open_url(url)).into_any_element(),
                                state_button("outline-toolchains", None, "Toolchains", t, toolchains).into_any_element(),
                            ],
                        )
                    }
                    Err(blocked) => (
                        format!("The outline needs it, and dove can't install it: {blocked}."),
                        vec![state_button("outline-toolchains", None, "Toolchains", t, toolchains).into_any_element()],
                    ),
                };
                centred_state(
                    icon(IconName::PackagePlus, t.text_secondary),
                    format!("{name} isn't installed"),
                    body,
                    vec![h_flex().gap(px(8.)).children(buttons).into_any_element()],
                    t,
                )
            }
        };
        state.into_any_element()
    }

    /// The server stopped: why, what it takes away, Restart and its log.
    fn render_stopped(&self, now: &ServerNow, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let failed = match &now.status {
            ServerStatus::Failed(reason) => Some(reason.as_str()),
            _ => None,
        };
        let log = self
            .file
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|file| file.read(cx).language_server())
            .map(|server| server.server_log(cx))
            .unwrap_or_default();
        let body = format!("{}Outline, hover, and go to definition are off until it restarts.", stop_reason(failed, &log));
        let memory = body.to_lowercase().contains("memory");
        let name = now.name;
        let file = self.file.clone();
        let explain_reason = body.clone();
        v_flex()
            .gap(px(10.))
            .pt(px(12.))
            .px(px(10.))
            .pb(px(12.))
            .child(
                v_flex()
                    .gap(px(7.))
                    .pt(px(10.))
                    .px(px(12.))
                    .pb(px(10.))
                    .rounded(px(9.))
                    .bg(with_alpha(t.red, 0x14))
                    .border_1()
                    .border_color(with_alpha(t.red, 0x59))
                    .child(
                        h_flex().gap(px(7.)).child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red)).child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(17.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(format!("{name} stopped")),
                        ),
                    )
                    .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(body))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .pt(px(2.))
                            .child(primary_button(
                                "outline-restart",
                                "Restart",
                                t,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(server) =
                                        file.as_ref().and_then(WeakEntity::upgrade).and_then(|file| file.read(cx).language_server())
                                    {
                                        server.restart(cx);
                                        this.status = Status::Loading;
                                        cx.notify();
                                    }
                                }),
                            ))
                            .child(state_button(
                                "outline-show-log",
                                None,
                                "Show log",
                                t,
                                cx.listener(|this, _, window, cx| {
                                    this.show_log(window, cx);
                                }),
                            )),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(10.))
                    .px(px(4.))
                    .child(super::parts::ai_button(
                        "outline-explain-stop",
                        "Explain",
                        t,
                        cx.listener(move |this, _, window, cx| {
                            let prompt = format!("The {name} language server stopped: \"{explain_reason}\" Why, and how do I fix it?");
                            let code = this.file.is_some().then(|| CodeRef { path: this.path.clone(), lines: None, text: None });
                            agents_panel::ask(prompt, code, window, cx);
                        }),
                    ))
                    .child(
                        div()
                            .id("outline-server-settings")
                            .control(accesskit::Role::Link, if memory { "Raise the memory limit" } else { "Server settings" }, t)
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(if memory { "Raise the memory limit" } else { "Server settings" })
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(crate::actions::OpenToolchainsSettings), cx);
                            }),
                    ),
            )
    }
}

/// Where server start times are kept, under dove's data folder.
const START_TIMES: &str = "server-start-times.json";

fn start_times_path() -> PathBuf {
    dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join(START_TIMES)
}

/// A server on a project, as the start times know it.
fn start_key(server: &str, root: &Path) -> String {
    format!("{server} {}", root.display())
}

fn load_start_times() -> HashMap<String, u64> {
    std::fs::read_to_string(start_times_path()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn save_start_times(times: &HashMap<String, u64>) {
    let path = start_times_path();
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, serde_json::to_string(times).unwrap_or_default()));
    if let Err(err) = written {
        log::debug!("couldn't keep the server's start time: {err}");
    }
}

/// The starting state's words, with how long the last start on this
/// project took when known ("About 20 s on this project.").
fn starting_text(last: Option<u64>) -> String {
    let lead = "The outline appears when it's ready.";
    match last {
        None => lead.to_string(),
        Some(secs) if secs < 60 => format!("{lead} About {} s on this project.", (secs.div_ceil(5) * 5).max(5)),
        Some(secs) => format!("{lead} About {} min on this project.", (secs + 30) / 60),
    }
}

/// Why the server stopped, as a sentence with a space after it ("It ran
/// out of memory (4 GB limit). "), or nothing when nobody said: the last
/// thing the server wrote to stderr is in its own words, so it comes before
/// dove's account of the failure (`failed`). Rust's backtrace hints aren't
/// a reason.
fn stop_reason(failed: Option<&str>, log: &[String]) -> String {
    let said = log
        .iter()
        .rev()
        .map(|line| line.trim())
        .find(|line| !line.is_empty() && !line.starts_with("note: run with") && !line.starts_with("stack backtrace"));
    let Some(reason) = said.or(failed.map(str::trim)).filter(|reason| !reason.is_empty()) else {
        return String::new();
    };
    let reason = reason.trim_end_matches('.');
    let mut chars = reason.chars();
    let first = chars.next().map(|first| first.to_uppercase().collect::<String>()).unwrap_or_default();
    format!("{first}{}. ", chars.as_str())
}

/// Tests (functions inside a `tests` module, or named `test_*`) whose
/// names one of `activities` mentions.
fn find_tests(level: &[OutlineSymbol], activities: &[String], path: &mut Vec<usize>, found: &mut HashSet<Vec<usize>>) {
    for (ix, symbol) in level.iter().enumerate() {
        path.push(ix);
        if matches!(symbol.kind, SymbolKind::FUNCTION | SymbolKind::METHOD)
            && activities.iter().any(|activity| activity.contains(symbol.name.as_str()))
        {
            found.insert(path.clone());
        }
        find_tests(&symbol.children, activities, path, found);
        path.pop();
    }
}

/// A symbol row's frame: 24px, indented by depth, blue when current.
fn row_frame(id: (&'static str, usize), depth: usize, current: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .h(px(t.tree_row()))
        .pl(px(8. + 14. * depth as f32))
        .pr(px(8.))
        .gap(px(7.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(current, |this| this.bg(with_alpha(t.blue, 0x24)))
        .when(!current, |this| this.hover(|this| this.bg(t.surface_hover)))
}

fn kind_cell(word: &'static str, color: Hsla, t: &Tokens) -> Div {
    div()
        .flex_none()
        .w(px(44.))
        // "variant" is a hair wider than the column: it runs into the gap
        // rather than wrapping.
        .whitespace_nowrap()
        .font_family(t.mono_font.clone())
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(10.5))
        .text_color(color)
        .child(word)
}

fn name_cell(name: SharedString, current: bool, t: &Tokens) -> Div {
    div()
        .flex_shrink(1.)
        .min_w_0()
        .truncate()
        .text_size(px(12.5))
        .text_color(t.text)
        .when(current, |this| this.font_weight(FontWeight::MEDIUM))
        .child(name)
}

impl Render for OutlineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let state = self.render_state(&t, cx);
        let project = self.deps.project.read(cx);
        let relative = project.relative(&self.path).unwrap_or_default();
        let has_file = self.file.is_some();
        // No filter or follow while the server is starting, missing, off or
        // stopped: the state sits right under the file, as drawn.
        let controls = has_file && matches!(self.status, Status::Loading | Status::Ready);
        let name: SharedString = self.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        let count = self.rows.len() + usize::from(self.imports.is_some());
        let current_name = self.current.as_ref().and_then(|path| symbol_at(&self.symbols, path)).map(|symbol| symbol.name.clone());
        let follow = self.follow;
        let sort = self.sort;
        let menu = self.menu.as_ref().map(|(menu, _)| crate::kit::menu_overlay(menu, cx));
        let _ = window;
        let list = (state.is_none()).then(|| {
            uniform_list(
                "outline-rows",
                count,
                cx.processor(|this, range: Range<usize>, _, cx| {
                    let t = tokens(cx);
                    range.map(|ix| div().w_full().pb(px(ROW_GAP)).child(this.render_row(ix, &t, cx)).into_any_element()).collect::<Vec<_>>()
                }),
            )
            .size_full()
            .track_scroll(&self.scroll)
        });

        v_flex()
            .id("dove-outline")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            // Keyboard focus on the outline is announced as its tree.
            .role(accesskit::Role::Tree)
            .aria_label("Outline")
            .size_full()
            .on_action(cx.listener(|this, _: &ExplainSymbol, window, cx| this.explain(window, cx)))
            .when(has_file, |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .pt(px(4.))
                        .px(px(12.))
                        .pb(px(6.))
                        .gap(px(7.))
                        .child(file_icon(&self.path, t.text_muted, &t).size(px(14.)))
                        .child(
                            div()
                                .flex_shrink(1.)
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink(1.)
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(short_dir(&relative)),
                        ),
                )
            })
            .when(controls, |this| {
                this.child(
                    div().flex_none().px(px(10.)).pb(px(6.)).child(
                        h_flex()
                            .h(px(28.))
                            .px(px(9.))
                            .gap(px(7.))
                            .rounded(px(7.))
                            .bg(t.surface_subtle)
                            .border_1()
                            .border_color(t.border_subtle)
                            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.filter).small().appearance(false).cleanable(true).px_0().text_size(px(12.5))),
                            ),
                    ),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .py(px(6.))
                        .px(px(12.))
                        .gap(px(6.))
                        .border_b_1()
                        .border_color(t.border_subtle)
                        .child(
                            h_flex()
                                .id("outline-follow")
                                .control(accesskit::Role::CheckBox, "Follow cursor", &t)
                                .aria_toggled(if follow { accesskit::Toggled::True } else { accesskit::Toggled::False })
                                .flex_none()
                                .gap(px(5.))
                                .pt(px(2.))
                                .pb(px(2.))
                                .pl(px(6.))
                                .pr(px(7.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .bg(if follow { with_alpha(t.blue, 0x24) } else { t.surface_subtle })
                                .when(follow, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.blue)))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(if follow { t.blue } else { t.text_secondary })
                                        .child("Follow cursor"),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.follow = !this.follow;
                                    if this.follow
                                        && let Some(cursor) = this.last_cursor
                                    {
                                        this.follow_line(cursor.0.saturating_sub(1), cx);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            h_flex()
                                .id("outline-sort")
                                .flex_none()
                                .gap(px(4.))
                                .py(px(2.))
                                .px(px(7.))
                                .rounded(px(5.))
                                .bg(t.surface_subtle)
                                .cursor_pointer()
                                .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(sort.label()))
                                .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                        this.open_sort_menu(event.position, window, cx);
                                    }),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    // The server's states are drawn edge to edge, with their
                    // own padding.
                    .when(controls, |this| this.pt(px(6.)).px(px(6.)).pb(px(8.)))
                    .children(state)
                    .children(list),
            )
            .when(has_file, |this| {
                let label = match &current_name {
                    Some(symbol) => format!("Explain {symbol}"),
                    None => format!("Explain {name}"),
                };
                this.child(ask_footer(
                    "outline-explain",
                    label,
                    crate::palette::keys_for(&ExplainSymbol, cx).unwrap_or_default(),
                    &t,
                    cx.listener(|this, _, window, cx| this.explain(window, cx)),
                ))
            })
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    fn symbol(name: &str, kind: SymbolKind, lines: (u32, u32), children: Vec<OutlineSymbol>) -> OutlineSymbol {
        OutlineSymbol { name: name.into(), kind, detail: None, lines, name_at: (lines.0, 0), children }
    }

    fn gutter() -> Vec<OutlineSymbol> {
        vec![
            symbol(
                "GutterWatcher",
                SymbolKind::STRUCT,
                (3, 6),
                vec![symbol("debounce", SymbolKind::FIELD, (4, 4), vec![]), symbol("task", SymbolKind::FIELD, (5, 5), vec![])],
            ),
            symbol(
                "GutterWatcher",
                SymbolKind::OBJECT,
                (8, 30),
                vec![symbol("spawn", SymbolKind::FUNCTION, (9, 18), vec![]), symbol("on_save", SymbolKind::FUNCTION, (20, 24), vec![])],
            ),
            symbol("MAX_HUNKS", SymbolKind::CONSTANT, (32, 32), vec![]),
            symbol("tests", SymbolKind::MODULE, (34, 50), vec![symbol("respects_setting", SymbolKind::FUNCTION, (36, 40), vec![])]),
        ]
    }

    fn names(symbols: &[OutlineSymbol], rows: &[Row]) -> Vec<String> {
        rows.iter().map(|row| format!("{}{}", "  ".repeat(row.depth), symbol_at(symbols, &row.path).unwrap().name)).collect()
    }

    #[test]
    fn rows_nest_and_closed_symbols_hide_their_children() {
        let symbols = gutter();
        let mut collapsed = HashSet::new();
        collapsed.insert(vec![0]);
        let shown = rows(&symbols, &collapsed, "", Sort::Position);
        assert_eq!(
            names(&symbols, &shown),
            ["GutterWatcher", "GutterWatcher", "  spawn", "  on_save", "MAX_HUNKS", "tests", "  respects_setting"]
        );
        assert!(!shown[0].expanded && shown[0].has_children);
    }

    #[test]
    fn a_filter_keeps_matches_and_what_holds_them_open() {
        let symbols = gutter();
        let mut collapsed = HashSet::new();
        collapsed.insert(vec![1]);
        let shown = rows(&symbols, &collapsed, "SAVE", Sort::Position);
        assert_eq!(names(&symbols, &shown), ["GutterWatcher", "  on_save"]);
    }

    #[test]
    fn sorting_by_name_and_by_kind_reorders_each_level() {
        let symbols = gutter();
        let by_name = rows(&symbols, &HashSet::new(), "", Sort::Name);
        assert_eq!(names(&symbols, &by_name)[..2], ["GutterWatcher".to_string(), "  debounce".into()]);
        assert_eq!(names(&symbols, &by_name).last().unwrap(), "  respects_setting");
        let by_kind = rows(&symbols, &HashSet::new(), "", Sort::Kind);
        assert_eq!(names(&symbols, &by_kind)[0], "tests");
    }

    #[test]
    fn the_cursor_is_in_the_innermost_symbol_holding_its_line() {
        let symbols = gutter();
        assert_eq!(at_line(&symbols, 12), Some(vec![1, 0]));
        assert_eq!(at_line(&symbols, 8), Some(vec![1]));
        assert_eq!(at_line(&symbols, 31), None);
    }

    #[test]
    fn a_change_marks_the_innermost_symbols_and_says_what_was_added() {
        let symbols = gutter();
        let touched = touched(&symbols, &[12..13, 20..25], std::slice::from_ref(&(20..25)));
        assert_eq!(touched.get(&vec![1, 0]), Some(&false));
        assert_eq!(touched.get(&vec![1, 1]), Some(&true));
        assert_eq!(touched.get(&vec![1]), None);
        assert_eq!(touched.len(), 2);
    }

    #[test]
    fn imports_count_top_level_statements() {
        let rust = "use std::time::Duration;\nuse crate::{\n    a,\n};\n\nmod tests {\n    use super::*;\n}\n";
        assert_eq!(imports(rust, Path::new("a.rs")), Some((2, 0)));
        let go = "package x\n\nimport (\n  \"fmt\"\n  \"os\"\n)\n";
        assert_eq!(imports(go, Path::new("a.go")), Some((2, 2)));
        assert_eq!(imports("fn main() {}", Path::new("a.rs")), None);
        assert_eq!(imports("use x;", Path::new("a.txt")), None);
    }

    #[test]
    fn kinds_read_as_their_language_writes_them() {
        assert_eq!(kind_word(SymbolKind::OBJECT, true).0, "impl");
        assert_eq!(kind_word(SymbolKind::INTERFACE, true).0, "trait");
        assert_eq!(kind_word(SymbolKind::METHOD, false), ("fn", Hue::Function));
        assert!(shows_detail(SymbolKind::FIELD) && !shows_detail(SymbolKind::FUNCTION));
    }

    #[test]
    fn an_impl_row_names_the_type_once() {
        assert_eq!(shown_name("impl", "impl GutterWatcher"), "GutterWatcher");
        assert_eq!(shown_name("impl", "impl Default for Settings"), "Default for Settings");
        // Only impls, and only a whole word.
        assert_eq!(shown_name("fn", "fn_table"), "fn_table");
        assert_eq!(shown_name("impl", "implode"), "implode");
        assert_eq!(shown_name("struct", "struct Foo"), "struct Foo");
    }

    #[test]
    fn work_reports_say_how_far_along_they_are() {
        assert_eq!(work_done("Indexing: 412/680 (dove_git)"), Some(412. / 680.));
        assert_eq!(work_done("Loading 60%"), Some(0.6));
        assert_eq!(work_done("cargo check"), None);
    }

    #[test]
    fn a_files_folder_shows_as_its_last_two_folders() {
        assert_eq!(short_dir("crates/dove-git/src/gutter.rs"), "dove-git/src");
        assert_eq!(short_dir("dove/src/settings.rs"), "dove/src");
        assert_eq!(short_dir("docs/settings.md"), "docs");
        assert_eq!(short_dir("CHANGELOG.md"), "");
    }

    #[test]
    fn the_start_estimate_rounds_to_what_a_person_would_say() {
        assert_eq!(starting_text(None), "The outline appears when it's ready.");
        assert_eq!(starting_text(Some(18)), "The outline appears when it's ready. About 20 s on this project.");
        assert_eq!(starting_text(Some(2)), "The outline appears when it's ready. About 5 s on this project.");
        assert_eq!(starting_text(Some(100)), "The outline appears when it's ready. About 2 min on this project.");
    }

    #[test]
    fn a_stop_is_explained_in_the_servers_own_words_first() {
        let log = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect::<Vec<_>>();
        let failed = Some("initialize failed: the language server closed the connection (exit code: 1)");
        assert_eq!(
            stop_reason(failed, &log(&["starting", "It ran out of memory (4 GB limit).", ""])),
            "It ran out of memory (4 GB limit). "
        );
        // A panic's last line is a hint, not the reason.
        assert_eq!(
            stop_reason(
                failed,
                &log(&["thread 'main' panicked at oom", "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace"])
            ),
            "Thread 'main' panicked at oom. "
        );
        assert_eq!(stop_reason(failed, &[]), "Initialize failed: the language server closed the connection (exit code: 1). ");
        assert_eq!(stop_reason(None, &log(&["  "])), "");
    }

    #[test]
    fn a_closed_symbol_stays_closed_when_an_edit_moves_it() {
        let old = gutter();
        let mut new = gutter();
        new.insert(0, symbol("added", SymbolKind::FUNCTION, (0, 0), vec![]));
        let closed: HashSet<Vec<usize>> = [vec![1], vec![3]].into();
        let kept = same_symbols(&old, &closed, &new);
        assert_eq!(kept, [vec![2], vec![4]].into());
        assert!(same_symbols(&old, &closed, &[]).is_empty());
    }
}
