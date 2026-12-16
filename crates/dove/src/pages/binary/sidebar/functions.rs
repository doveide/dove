//! The Functions tab: the whole-file analysis' status line (or, while the
//! file is read, its progress: state 2), the filter with its `.*` toggle,
//! the list header `ALL FUNCTIONS ⌄ 522 | ADDRESS` whose ⌄ chooses the
//! kind (state 14: All functions, Named, Unnamed, Imports, Exports,
//! Partial, Changed by agents, Bookmarked, each with its count), then the
//! rows. Every page of `list_functions` is read in the background so the
//! counts are whole; imports and exports come from the file's tables.
//! The row of the function the session is at is selected; a click goes to
//! a function.

use std::{collections::HashMap, ops::Range};

use dove_binary::{
    Client,
    wire::{
        BinaryRef, Preparing, Status,
        common::PREPARE_BUDGET_MS,
        functions::{FunctionPage, FunctionRow, ListFunctions},
        symbols::{self, SymbolPage, SymbolRow, Table},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::{ManagedTooltipExt as _, Tooltip};
use gpui_kit::component::{Icon, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    dropdown::{self, Item},
    fetch,
    parts::{self, Needle, Notice},
    reading,
};
use crate::{
    binary::{
        analysis::{Analysis, FunctionResult, Phase, Run},
        learn::Learn,
        session::{BinaryKey, BinarySession, Place, SessionEvent},
    },
    kit::{Control as _, spinner},
    panes::sidebar::parts::{skeleton_row, state_button, thousands},
    theme::{Tokens, tokens},
};

/// The filter's placeholder over a function list.
const FILTER_PLACEHOLDER: &str = "Filter by name or address";

/// Which rows the list shows (state 14's menu, in its order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    #[default]
    All,
    Named,
    Unnamed,
    Imports,
    Exports,
    Partial,
    ChangedByAgents,
    Bookmarked,
}

impl Kind {
    const MENU: [Option<Kind>; 9] = [
        Some(Kind::All),
        Some(Kind::Named),
        Some(Kind::Unnamed),
        Some(Kind::Imports),
        Some(Kind::Exports),
        None,
        Some(Kind::Partial),
        Some(Kind::ChangedByAgents),
        Some(Kind::Bookmarked),
    ];

    /// The menu's words.
    fn label(self) -> &'static str {
        match self {
            Kind::All => "All functions",
            Kind::Named => "Named",
            Kind::Unnamed => "Unnamed",
            Kind::Imports => "Imports",
            Kind::Exports => "Exports",
            Kind::Partial => "Partial",
            Kind::ChangedByAgents => "Changed by agents",
            Kind::Bookmarked => "Bookmarked",
        }
    }

    /// The kind lists the file's import or export table, not functions.
    fn table(self) -> Option<Table> {
        match self {
            Kind::Imports => Some(Table::Imports),
            Kind::Exports => Some(Table::Exports),
            _ => None,
        }
    }
}

/// What the kinds besides the function rows' own need to know.
pub(super) struct Marks<'a> {
    pub partial: &'a dyn Fn(u64) -> bool,
    pub changed: &'a dyn Fn(u64) -> bool,
    pub bookmarked: &'a dyn Fn(u64) -> bool,
}

/// Whether `kind` keeps the function `row`.
pub(super) fn keeps(kind: Kind, row: &FunctionRow, marks: &Marks) -> bool {
    match kind {
        Kind::All => true,
        Kind::Named => row.is_named(),
        Kind::Unnamed => !row.is_named(),
        Kind::Partial => (marks.partial)(row.address),
        Kind::ChangedByAgents => (marks.changed)(row.address),
        Kind::Bookmarked => (marks.bookmarked)(row.address),
        Kind::Imports | Kind::Exports => false,
    }
}

/// Whether the filter keeps the function `row`: its shown or raw name, or
/// its address (`0x` or not).
pub(super) fn row_matches(needle: &Needle, row: &FunctionRow) -> bool {
    let address = format!("0x{:x}", row.address);
    needle.matches([row.display_name().as_str(), row.name.as_deref().unwrap_or_default(), address.as_str()])
}

/// One binary's function list, as far as it is loaded.
struct List {
    /// The binary the pages must name: the opened binary's ID until the
    /// first page, then the image that page names (a container's first page
    /// names the image the engine selected in it, and so do the rest).
    id: String,
    rows: Vec<FunctionRow>,
    total: Option<usize>,
    /// Where the next page starts; `None` once every row is loaded.
    next_offset: Option<usize>,
    status: Status,
    reasons: Vec<String>,
    /// The engine is preparing the function index for the page asked for.
    preparing: Option<Preparing>,
    error: Option<String>,
    loading: Option<Task<()>>,
}

/// What the next page asks for and what it must continue.
struct Request {
    id: String,
    offset: usize,
    total: Option<usize>,
    last: Option<u64>,
}

impl Request {
    fn arguments(&self) -> serde_json::Value {
        ListFunctions {
            binary: BinaryRef::Id(self.id.clone()),
            offset: self.offset,
            limit: ListFunctions::MAX_LIMIT,
            budget_ms: PREPARE_BUDGET_MS,
        }
        .arguments()
    }

    fn check(&self, reply: &serde_json::Value) -> Result<FunctionPage, String> {
        FunctionPage::checked(reply, &self.id, self.offset, self.total, self.last)
    }
}

impl List {
    fn new(id: String) -> List {
        List {
            id,
            rows: Vec::new(),
            total: None,
            next_offset: Some(0),
            status: Status::Missing,
            reasons: Vec::new(),
            preparing: None,
            error: None,
            loading: None,
        }
    }

    /// The next page to ask for, unless one is on its way, the last one
    /// failed or every row is loaded.
    fn request(&self) -> Option<Request> {
        let offset = self.next_offset.filter(|_| self.loading.is_none() && self.error.is_none())?;
        Some(Request { id: self.id.clone(), offset, total: self.total, last: self.rows.last().map(|row| row.address) })
    }

    /// Every page is in.
    fn loaded(&self) -> bool {
        self.next_offset.is_none() && self.total.is_some()
    }

    /// Append a checked page.
    fn accept(&mut self, page: FunctionPage) {
        if let Some(id) = page.binary_id {
            self.id = id;
        }
        self.rows.extend(page.rows);
        self.total = page.total;
        self.next_offset = page.next_offset;
        self.status = page.status;
        if !page.partial_reasons.is_empty() || self.next_offset.is_none() {
            self.reasons = page.partial_reasons;
        }
    }
}

/// One binary's import or export table.
struct SymbolTable {
    tool: &'static str,
    rows: Vec<SymbolRow>,
    next_offset: Option<usize>,
    error: Option<String>,
    loading: Option<Task<()>>,
}

/// One binary's lists.
struct Binary {
    list: List,
    /// The list read again after names changed: it replaces `list` once
    /// whole, so the rows never blink out meanwhile.
    next: Option<List>,
    tables: HashMap<Table, SymbolTable>,
}

/// A line of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Function(usize),
    Symbol(usize),
}

/// What the shown lines were made for: the binary, kind, filter, rows
/// read and the marks' generation.
type ShownFor = (BinaryKey, Kind, String, usize, usize, u64);

pub struct FunctionsTab {
    session: Entity<BinarySession>,
    analysis: Entity<Analysis>,
    learn: Entity<Learn>,
    libraries: Entity<crate::pages::binary::libraries::Libraries>,
    filter: Entity<InputState>,
    filters: parts::FilterMemory<BinaryKey>,
    regex: bool,
    kind: Kind,
    binaries: HashMap<BinaryKey, Binary>,
    shown: Vec<Line>,
    shown_for: Option<ShownFor>,
    /// Bumped when the analysis or the marks change what a kind keeps.
    generation: u64,
    scroll: UniformListScrollHandle,
    menu: dropdown::Open,
    /// Package contents already observed.
    watched: std::collections::HashSet<EntityId>,
    /// The filter's placeholder now (a package's differs).
    placeholder: &'static str,
    _subscriptions: Vec<Subscription>,
}

impl FunctionsTab {
    pub fn new(session: Entity<BinarySession>, analysis: Entity<Analysis>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(FILTER_PLACEHOLDER));
        let learn = Learn::of(&session, cx);
        let libraries = crate::pages::binary::libraries::Libraries::of(&session, cx);
        let subscriptions = vec![
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.filter_changed(cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            }),
            cx.subscribe_in(&session, window, |this, _, event: &SessionEvent, window, cx| match *event {
                SessionEvent::Ready(_) | SessionEvent::Activated(_) => {
                    this.show_filter(window, cx);
                    this.ensure(cx);
                    this.reveal(cx);
                }
                SessionEvent::Navigated(_) => this.reveal(cx),
                SessionEvent::Closed(key) => {
                    this.binaries.remove(&key);
                    this.shown.clear();
                    this.shown_for = None;
                    this.filters.forget(|shown| *shown == key);
                }
                SessionEvent::Opened(_) | SessionEvent::Selected(_) | SessionEvent::Reconnected => {}
            }),
            cx.observe(&analysis, |this, _, cx| {
                this.generation += 1;
                cx.notify();
            }),
            // An agent's rename or a kept change is a new name: the list is
            // read again, and the marks redrawn.
            cx.observe(&learn, |this, _, cx| {
                this.generation += 1;
                this.reload(cx);
            }),
            // Library names are saved annotations: the list is read again to show them.
            cx.observe(&libraries, |this, _, cx| this.reload(cx)),
        ];
        let mut this = Self {
            session,
            analysis,
            learn,
            libraries,
            filter,
            filters: parts::FilterMemory::new(),
            regex: false,
            kind: Kind::All,
            binaries: HashMap::new(),
            shown: Vec::new(),
            shown_for: None,
            generation: 0,
            scroll: UniformListScrollHandle::new(),
            menu: None,
            watched: std::collections::HashSet::new(),
            placeholder: FILTER_PLACEHOLDER,
            _subscriptions: subscriptions,
        };
        this.show_filter(window, cx);
        this.ensure(cx);
        this
    }

    /// Put the active binary's own filter in the field.
    fn show_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.session.read(cx).active_key()
            && parts::show_filter(&mut self.filters, &self.filter, key, window, cx)
        {
            self.filter_changed(cx);
        }
    }

    /// Read the active binary's function list again (names changed).
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.session.read(cx).active_key() else {
            return;
        };
        if let Some(binary) = self.binaries.get_mut(&key)
            && binary.list.loaded()
        {
            binary.next = Some(List::new(binary.list.id.clone()));
            self.load_more(key, true, cx);
        }
        cx.notify();
    }

    /// Give the filter the keys (Go to function…).
    pub fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |filter, cx| filter.focus(window, cx));
    }

    fn needle(&self, cx: &App) -> Needle {
        Needle::new(&self.filter.read(cx).value(), self.regex)
    }

    /// Start the active binary's lists when it has none.
    fn ensure(&mut self, cx: &mut Context<Self>) {
        let Some(source) = fetch::Source::active(&self.session, cx) else {
            return;
        };
        let binary = self.session.read(cx).get(source.key);
        let format = binary.and_then(|binary| binary.facts.as_ref()).map(|facts| facts.format.to_string());
        // Java and WebAssembly list their methods on their own page.
        let native = !binary.is_some_and(crate::pages::binary::package::managed_only);
        if let std::collections::hash_map::Entry::Vacant(entry) = self.binaries.entry(source.key) {
            let tables = [Table::Imports, Table::Exports]
                .into_iter()
                .filter_map(|table| {
                    let tool = symbols::tool(format.as_deref()?, table)?;
                    Some((table, SymbolTable { tool, rows: Vec::new(), next_offset: Some(0), error: None, loading: None }))
                })
                .collect();
            entry.insert(Binary { list: List::new(source.id), next: None, tables });
            if native {
                self.load_more(source.key, false, cx);
                for table in [Table::Imports, Table::Exports] {
                    self.load_table(source.key, table, cx);
                }
            }
        }
        cx.notify();
    }

    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.session.read(cx).active_key()
            && let Some(contents) = crate::pages::binary::package::contents_if_open(&self.session, key, cx)
        {
            let text = self.filter.read(cx).value().to_string();
            contents.update(cx, |contents, cx| contents.set_filter(&text, cx));
        }
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.filter_changed(cx);
    }

    fn toggle_regex(&mut self, cx: &mut Context<Self>) {
        self.regex = !self.regex;
        self.filter_changed(cx);
    }

    /// Ask for the next page of `key`'s list, unless one is on its way or
    /// all are loaded. Every page is read, one after another, so the kinds'
    /// counts are whole.
    fn load_more(&mut self, key: BinaryKey, fresh: bool, cx: &mut Context<Self>) {
        let Some(client) = self.client(key, cx) else {
            return;
        };
        let Some(list) = self.binaries.get_mut(&key).and_then(|binary| if fresh { binary.next.as_mut() } else { Some(&mut binary.list) })
        else {
            return;
        };
        let Some(request) = list.request() else {
            return;
        };
        let arguments = request.arguments();
        list.loading = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let reply = fetch::call(&client, "list_functions", arguments, &executor, |preparing| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(binary) = this.binaries.get_mut(&key)
                        && !fresh
                    {
                        binary.list.preparing = Some(preparing.unwrap_or_default());
                        cx.notify();
                    }
                });
            })
            .await;
            let page = reply.and_then(|reply| request.check(&reply));
            let _ = this.update(cx, |this, cx| this.received(key, fresh, page, cx));
        }));
    }

    fn client(&self, key: BinaryKey, cx: &App) -> Option<Client> {
        self.session.read(cx).get(key).and_then(|binary| binary.client.clone())
    }

    fn received(&mut self, key: BinaryKey, fresh: bool, page: Result<FunctionPage, String>, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get_mut(&key) else {
            return;
        };
        if fresh {
            let Some(next) = binary.next.as_mut() else {
                return;
            };
            next.loading = None;
            match page {
                Ok(page) => next.accept(page),
                // The rows shown stay as they were.
                Err(_) => binary.next = None,
            }
            if binary.next.as_ref().is_some_and(List::loaded) {
                binary.list = binary.next.take().expect("checked");
                self.shown_for = None;
                self.reveal(cx);
            } else {
                self.load_more(key, true, cx);
            }
            cx.notify();
            return;
        }
        let list = &mut binary.list;
        list.loading = None;
        list.preparing = None;
        match page {
            Ok(page) => {
                list.accept(page);
                self.load_more(key, false, cx);
                self.reveal(cx);
            }
            Err(message) => list.error = Some(message),
        }
        cx.notify();
    }

    /// Read `key`'s import or export table, every page.
    fn load_table(&mut self, key: BinaryKey, table: Table, cx: &mut Context<Self>) {
        let Some(client) = self.client(key, cx) else {
            return;
        };
        let image_base = self.session.read(cx).get(key).and_then(|binary| binary.facts.as_ref()?.image_base);
        let Some(binary) = self.binaries.get_mut(&key) else {
            return;
        };
        let id = binary.list.id.clone();
        let Some(symbols) = binary.tables.get_mut(&table) else {
            return;
        };
        let Some(offset) = symbols.next_offset.filter(|_| symbols.loading.is_none() && symbols.error.is_none()) else {
            return;
        };
        let tool = symbols.tool;
        let arguments = symbols::arguments(tool, table, &id, offset);
        symbols.loading = Some(cx.spawn(async move |this, cx| {
            // The PE table readers answer without a status: the page is the
            // answer, or the call fails.
            let page = client
                .call(tool, arguments)
                .await
                .map_err(|error| dove_binary::wire::text::document(&error.message()))
                .and_then(|reply| SymbolPage::parse(tool, &reply, image_base));
            let _ = this.update(cx, |this, cx| {
                let Some(symbols) = this.binaries.get_mut(&key).and_then(|binary| binary.tables.get_mut(&table)) else {
                    return;
                };
                symbols.loading = None;
                match page {
                    Ok(page) => {
                        let read = page.rows.len();
                        symbols.rows.extend(page.rows);
                        // A continuation that does not move on ends the table.
                        symbols.next_offset = page.next_offset.filter(|next| read > 0 && *next > offset);
                        this.load_table(key, table, cx);
                    }
                    Err(message) => symbols.error = Some(message),
                }
                cx.notify();
            });
        }));
    }

    fn retry(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if let Some(binary) = self.binaries.get_mut(&key) {
            binary.list.error = None;
        }
        self.load_more(key, false, cx);
        cx.notify();
    }

    /// The active binary's function start the session is at.
    fn current(&self, cx: &App) -> Option<u64> {
        let binary = self.session.read(cx).active()?;
        // A page in front (the Overview, Types) is no function of the list.
        if binary.page.is_some() {
            return None;
        }
        binary.place.as_ref()?.function
    }

    /// Scroll the session's function into view, when it is shown.
    fn reveal(&mut self, cx: &mut Context<Self>) {
        let Some(function) = self.current(cx) else {
            return;
        };
        let Some(key) = self.session.read(cx).active_key() else {
            return;
        };
        // The lines shown are made for this binary's list as it is now.
        self.refresh_shown(key, cx);
        let Some(binary) = self.binaries.get(&key) else {
            return;
        };
        if let Some(ix) = self
            .shown
            .iter()
            .position(|line| matches!(line, Line::Function(row) if binary.list.rows.get(*row).is_some_and(|row| row.address == function)))
        {
            // The function gone to sits mid-list, with its neighbours around it (A3).
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
    }

    fn go(&mut self, key: BinaryKey, line: Line, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get(&key) else {
            return;
        };
        let place = match line {
            Line::Function(row) => {
                let Some(row) = binary.list.rows.get(row) else {
                    return;
                };
                Place { function: Some(row.address), address: Some(row.address), name: Some(row.display_name().into()) }
            }
            Line::Symbol(row) => {
                let Some(row) = self.kind.table().and_then(|table| binary.tables.get(&table)?.rows.get(row)) else {
                    return;
                };
                let Some(address) = row.address else {
                    return;
                };
                Place { function: None, address: Some(address), name: Some(row.name.clone().into()) }
            }
        };
        self.session.update(cx, |session, cx| session.navigate(key, place, cx));
    }

    /// Rebuild the shown lines when what they were made for changed.
    fn refresh_shown(&mut self, key: BinaryKey, cx: &App) {
        let needle = self.needle(cx);
        let Some(binary) = self.binaries.get(&key) else {
            self.shown.clear();
            return;
        };
        let table_rows = self.kind.table().and_then(|table| binary.tables.get(&table)).map_or(0, |table| table.rows.len());
        let shown_for = (key, self.kind, needle.key(), binary.list.rows.len(), table_rows, self.generation);
        if self.shown_for.as_ref() == Some(&shown_for) {
            return;
        }
        self.shown_for = Some(shown_for);
        self.shown.clear();
        if let Some(table) = self.kind.table() {
            if let Some(table) = binary.tables.get(&table) {
                self.shown.extend(
                    table.rows.iter().enumerate().filter(|(_, row)| needle.matches([row.name.as_str()])).map(|(ix, _)| Line::Symbol(ix)),
                );
            }
            return;
        }
        let analysis = self.analysis.read(cx);
        let run = analysis.run(key);
        let learn = self.learn.read(cx);
        let partial = |address: u64| run.is_some_and(|run| run.result(address) == Some(FunctionResult::Partial));
        let changed = |address: u64| learn.changed_by_agent(key, address);
        let bookmarked = |address: u64| learn.bookmarked(key, address);
        let marks = Marks { partial: &partial, changed: &changed, bookmarked: &bookmarked };
        let kind = self.kind;
        self.shown.extend(
            binary
                .list
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| keeps(kind, row, &marks) && row_matches(&needle, row))
                .map(|(ix, _)| Line::Function(ix)),
        );
    }

    /// State 14's menu: each kind with its count, the shown one checked.
    fn open_kind_menu(&mut self, key: BinaryKey, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get(&key) else {
            return;
        };
        let rows = &binary.list.rows;
        let loaded = binary.list.next_offset.is_none();
        let named = rows.iter().filter(|row| row.is_named()).count();
        let run = self.analysis.read(cx).run(key);
        let learn = self.learn.read(cx);
        let table_count = |table: Table| -> Option<usize> {
            let symbols = binary.tables.get(&table)?;
            symbols.next_offset.is_none().then_some(symbols.rows.len())
        };
        let count = |kind: Kind| -> Option<usize> {
            match kind {
                Kind::All => binary.list.total,
                Kind::Named => loaded.then_some(named),
                Kind::Unnamed => loaded.then_some(rows.len() - named),
                Kind::Imports => table_count(Table::Imports),
                Kind::Exports => table_count(Table::Exports),
                Kind::Partial => run.filter(|run| !run.phase.is_active()).map(|run| run.partial().count()),
                Kind::ChangedByAgents => Some(learn.agent_changed_functions(key).len()),
                Kind::Bookmarked => Some(learn.bookmarked_functions(key).len()),
            }
        };
        let this = cx.weak_entity();
        let items = Kind::MENU
            .into_iter()
            .map(|kind| {
                let Some(kind) = kind else {
                    return Item::Separator;
                };
                let this = this.clone();
                let item = Item::new(kind.label()).checked(self.kind == kind).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.set_kind(kind, cx));
                });
                match count(kind) {
                    Some(count) => item.count(thousands(count)),
                    None => item.count("…"),
                }
            })
            .collect();
        let below = point(position.x - px(4.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 260., below, window, cx));
        cx.notify();
    }

    /// The line under the picker: how many functions, and how far the
    /// whole-file analysis is.
    fn render_status(&self, binary: &Binary, run: Option<&Run>, key: BinaryKey, t: &Tokens) -> AnyElement {
        let list = &binary.list;
        let functions = list.total.or(run.and_then(|run| run.counts).map(|counts| counts.candidates));
        let Some(functions) = functions else {
            let text = if list.error.is_some() { "Functions couldn't be listed" } else { "Listing functions…" };
            return parts::status_line(Some(spinner(10., t.text_muted).into_any_element()), text, t).into_any_element();
        };
        let count = format!("{} functions", thousands(functions));
        let (icon, text, tip): (AnyElement, String, Option<String>) = match run.map(|run| &run.phase) {
            Some(Phase::Finished) => {
                let text = match run.and_then(|run| run.elapsed) {
                    Some(elapsed) => format!("{count} · all decompiled in {}", crate::binary::analysis::duration_text(elapsed)),
                    None => format!("{count} · all decompiled"),
                };
                (parts::status_icon(IconName::CircleCheck, 10., t.green), text, None)
            }
            Some(Phase::Stopped(reason)) => {
                let done = run
                    .and_then(|run| run.counts)
                    .map_or_else(String::new, |counts| format!(" at {} of {}", thousands(counts.done()), thousands(counts.candidates)));
                (
                    parts::status_icon(IconName::CircleAlert, 10., t.yellow),
                    format!("{count} · stopped{done}: {reason}"),
                    Some("Click to go on where it stopped. What it read is kept.".to_owned()),
                )
            }
            Some(Phase::Failed(message)) => (
                parts::status_icon(IconName::TriangleAlert, 10., t.red),
                format!("{count} · analysis failed"),
                Some(format!("{message}\nClick to try again. What it read is kept.")),
            ),
            Some(Phase::Unsupported(message)) => {
                (parts::status_icon(IconName::SquareFunction, 10., t.text_muted), count, Some(message.clone()))
            }
            Some(Phase::Waiting | Phase::Starting | Phase::Running) => {
                (spinner(10., t.blue).into_any_element(), format!("{count} · decompiling"), None)
            }
            None => (
                parts::status_icon(IconName::SquareFunction, 10., t.text_muted),
                format!("{count} · not decompiled yet"),
                Some("Click to analyze the whole file.".to_owned()),
            ),
        };
        let tip = match (tip, list.reasons.is_empty()) {
            (tip, true) => tip,
            (Some(tip), false) => Some(format!("{tip}\n\nThe function index is partial: {}", list.reasons.join("; "))),
            (None, false) => Some(format!("The function index is partial: {}", list.reasons.join("; "))),
        };
        let restartable = matches!(run.map(|run| &run.phase), None | Some(Phase::Stopped(_) | Phase::Failed(_)));
        let analysis = self.analysis.clone();
        div()
            .id("binary-functions-status")
            .w_full()
            .child(parts::status_line(Some(icon), text, t))
            .when_some(tip, |this, tip| this.managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
            .when(restartable, |this| {
                this.cursor_pointer().on_click(move |_, _, cx| analysis.update(cx, |analysis, cx| analysis.start(key, cx)))
            })
            .into_any_element()
    }

    fn render_row(&self, key: BinaryKey, ix: usize, current: Option<u64>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(binary) = self.binaries.get(&key) else {
            return div().into_any_element();
        };
        let Some(&line) = self.shown.get(ix) else {
            return div().into_any_element();
        };
        let click = cx.listener(move |this, _, _, cx| this.go(key, line, cx));
        match line {
            Line::Function(row) => {
                let row = &binary.list.rows[row];
                let run = self.analysis.read(cx).run(key);
                let learn = self.learn.read(cx);
                function_row(FunctionLine::of(row, run, learn, self.libraries.read(cx), key, current), ix, t)
                    .on_click(click)
                    .into_any_element()
            }
            Line::Symbol(row) => {
                let Some(row) = self.kind.table().and_then(|table| binary.tables.get(&table)?.rows.get(row)) else {
                    return div().into_any_element();
                };
                let selected = row.address.is_some()
                    && self.session.read(cx).active().and_then(|binary| binary.place.as_ref()?.address) == row.address;
                let library = row.library.clone();
                parts::row_frame(("binary-symbol", ix), 0., selected, t)
                    .control(accesskit::Role::ListItem, row.name.clone(), t)
                    .aria_selected(selected)
                    .child(Icon::new(IconName::SquareFunction).flex_none().size(px(13.)).text_color(t.text_muted))
                    .child(parts::name_cell(row.name.clone(), t.text, selected))
                    .child(div().flex_1())
                    .children(row.address.map(|address| parts::address_cell(address, selected, t)))
                    .when_some(library, |this, library| {
                        this.managed_tooltip(move |window, cx| Tooltip::new(library.clone()).build(window, cx))
                    })
                    .on_click(click)
                    .into_any_element()
            }
        }
    }
}

/// What a function row shows.
pub(super) struct FunctionLine {
    pub address: u64,
    pub name: String,
    pub named: bool,
    pub export: bool,
    pub selected: bool,
    pub partial: bool,
    /// While the file is read: whether its result is in (`Some(true)`),
    /// waited for (`Some(false)`).
    pub ready: Option<bool>,
    pub changed_by_agent: bool,
    pub renamed_by_you: bool,
    pub bookmarked: bool,
    pub inferred: Option<String>,
    /// The library a library name came from (C5): "vcruntime".
    pub library: Option<String>,
}

impl FunctionLine {
    fn of(
        row: &FunctionRow,
        run: Option<&Run>,
        learn: &Learn,
        libraries: &crate::pages::binary::libraries::Libraries,
        key: BinaryKey,
        current: Option<u64>,
    ) -> FunctionLine {
        let result = run.and_then(|run| run.result(row.address));
        let reading = run.is_some_and(|run| run.phase.is_active());
        FunctionLine {
            address: row.address,
            name: row.display_name(),
            named: row.is_named(),
            export: row.is_export(),
            selected: current == Some(row.address),
            partial: result == Some(FunctionResult::Partial),
            ready: reading.then(|| result.is_some_and(|result| result != FunctionResult::Pending)),
            changed_by_agent: learn.changed_by_agent(key, row.address),
            renamed_by_you: learn.renamed_by_you(key, row.address),
            bookmarked: learn.bookmarked(key, row.address),
            inferred: row.inferred(),
            library: libraries.library_name(key, row.address).map(|name| name.library.to_string()),
        }
    }
}

/// A function row (A3's "row/…"; state 2's while the file is read): the
/// icon, the name, a yellow dot when partial, the pencil of a rename, then
/// the address, or "ready"/"waiting".
pub(super) fn function_row(line: FunctionLine, ix: usize, t: &Tokens) -> Stateful<Div> {
    let waiting = line.ready == Some(false);
    let icon: AnyElement = if waiting {
        Icon::new(IconName::LoaderCircle).flex_none().size(px(11.)).text_color(t.text_faint).into_any_element()
    } else {
        Icon::new(IconName::SquareFunction)
            .flex_none()
            .size(px(13.))
            .text_color(if line.named || line.selected { t.text_muted } else { t.text_faint })
            .into_any_element()
    };
    let name_color = match (waiting, line.named || line.selected || line.ready == Some(true)) {
        (true, _) => t.text_faint,
        (false, true) => t.text,
        (false, false) => t.text_secondary,
    };
    let pencil = match (line.changed_by_agent, line.renamed_by_you) {
        (true, _) => Some(t.pink),
        (false, true) => Some(t.blue),
        _ => None,
    };
    let spoken = format!("{} at {:x}", line.name, line.address);
    // A library name says where it came from ("memcpy · vcruntime").
    let tip = match (line.library.as_deref(), line.inferred) {
        (Some(library), Some(inferred)) => Some(format!("{} · {library}\n{inferred}", line.name)),
        (Some(library), None) => Some(format!("{} · {library}", line.name)),
        (None, inferred) => inferred,
    };
    parts::row_frame(("binary-function", ix), 0., line.selected, t)
        .control(accesskit::Role::ListItem, spoken, t)
        .aria_selected(line.selected)
        .child(icon)
        .child(parts::name_cell(line.name, name_color, line.selected))
        .when(line.export && line.ready.is_some(), |this| this.child(parts::tag("export", t)))
        .when(line.partial, |this| this.child(div().flex_none().size(px(6.)).rounded_full().bg(t.yellow)))
        .child(div().flex_1())
        .when(line.bookmarked, |this| this.child(Icon::new(IconName::Bookmark).flex_none().size(px(10.)).text_color(t.yellow)))
        .when_some(pencil, |this, color| this.child(Icon::new(IconName::Pencil).flex_none().size(px(10.)).text_color(color)))
        .child(match line.ready {
            Some(ready) => div()
                .flex_none()
                .text_size(px(11.))
                .line_height(px(13.))
                .text_color(if ready { t.text_muted } else { t.text_faint })
                .child(if ready { "ready" } else { "waiting" }),
            None => parts::address_cell(line.address, line.selected, t),
        })
        .when_some(tip, |this, tip| this.managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
}

impl Render for FunctionsTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(key) = self.session.read(cx).active_key() else {
            return div().into_any_element();
        };
        // A package (APK, IPSW, disc) lists its parts instead (D1, D2, state 18).
        let contents = crate::pages::binary::package::contents(&self.session, key, cx);
        let placeholder = contents.as_ref().map_or(FILTER_PLACEHOLDER, |contents| contents.read(cx).filter_placeholder());
        if self.placeholder != placeholder {
            self.placeholder = placeholder;
            self.filter.update(cx, |filter, cx| filter.set_placeholder(placeholder, window, cx));
        }
        if let Some(contents) = contents {
            if self.watched.insert(contents.entity_id()) {
                self._subscriptions.push(cx.observe(&contents, |_, _, cx| cx.notify()));
            }
            let focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
            let field = parts::filter_field(&self.filter, focused, None, &t);
            return super::contents::render(&contents, field, &t, cx);
        }
        if !self.binaries.contains_key(&key) {
            return div().into_any_element();
        }
        self.refresh_shown(key, cx);
        let current = self.current(cx);
        let needle = self.needle(cx);
        let filtered = !needle.is_empty();
        let shown = self.shown.len();
        let analysis = self.analysis.clone();
        let analysis = analysis.read(cx);
        let run = analysis.run(key);
        // Not a program (a PDF, a picture), or managed code: one plain
        // line, no list.
        let plain = run.and_then(|run| match &run.phase {
            Phase::Unsupported(why) if [crate::binary::analysis::UNREADABLE, crate::binary::analysis::MANAGED].contains(&why.as_str()) => {
                Some(why.clone())
            }
            _ => None,
        });
        if let Some(why) = plain {
            return v_flex()
                .id("binary-functions-tab")
                .size_full()
                .child(parts::status_line(Some(parts::status_icon(IconName::Info, 12., t.text_muted)), why, &t))
                .into_any_element();
        }
        let reading = run.filter(|run| run.phase.is_active());
        let binary = &self.binaries[&key];
        let top = match reading {
            Some(run) => {
                let analysis = self.analysis.clone();
                div()
                    .id("binary-reading-stop")
                    .w_full()
                    .child(reading::progress(run, &t))
                    .managed_tooltip(|window, cx| Tooltip::new("Click to stop reading. What was read is kept.").build(window, cx))
                    .on_click(move |_, _, cx| analysis.update(cx, |analysis, cx| analysis.stop(key, cx)))
                    .into_any_element()
            }
            None => self.render_status(binary, run, key, &t),
        };
        let list = &binary.list;
        let table = self.kind.table().map(|table| binary.tables.get(&table));
        let (label, count) = if filtered {
            (parts::matches(shown), None)
        } else {
            let count = match (self.kind, table) {
                (Kind::All, _) => list.total.unwrap_or(shown),
                _ => shown,
            };
            (self.kind.label().to_owned(), Some(thousands(count)))
        };
        let header = parts::list_header(
            parts::header_menu(label, count, &t)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| this.open_kind_menu(key, event.position, window, cx)),
                )
                .into_any_element(),
            Some("Address"),
            &t,
        );
        let notice = match (&list.error, &list.preparing, &needle) {
            (_, _, Needle::Invalid(message)) => Some(parts::notice("binary-functions-notice", Notice::Failed(message.clone()), &t)),
            (Some(error), _, _) => Some(parts::notice("binary-functions-notice", Notice::Failed(error.clone()), &t)),
            (None, Some(preparing), _) => Some(parts::notice(
                "binary-functions-notice",
                Notice::Preparing(fetch::preparing_text(Some(preparing), "the functions")),
                &t,
            )),
            _ => None,
        };
        let failed = list.error.is_some();
        let loading = match table {
            Some(Some(table)) => table.next_offset.is_some() && table.error.is_none(),
            Some(None) => false,
            None => list.next_offset.is_some() && !failed,
        };
        let empty: Option<AnyElement> = if shown > 0 {
            None
        } else if self.kind == Kind::All && list.total.is_none() && !failed {
            Some(
                v_flex()
                    .children((0..8).map(|ix| skeleton_row(("binary-function-skeleton", ix), 0., 90. + 9. * (ix % 4) as f32, 0x0f, &t, cx)))
                    .into_any_element(),
            )
        } else if failed && table.is_none() {
            None
        } else if loading {
            Some(parts::footnote("Reading…", 10., &t).into_any_element())
        } else {
            let text = match (table, filtered) {
                (Some(None), _) => "This file has no such table.".to_owned(),
                (Some(Some(table)), _) if table.error.is_some() => table.error.clone().unwrap_or_default(),
                (_, true) => "No function matches.".to_owned(),
                (_, false) => format!("No function is {}.", self.kind.label().to_lowercase()),
            };
            Some(parts::footnote(text, 10., &t).into_any_element())
        };
        let focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
        let regex = parts::regex_toggle("binary-functions-regex", self.regex, &t, cx.listener(|this, _, _, cx| this.toggle_regex(cx)));
        let list_view = (shown > 0).then(|| {
            uniform_list(
                "binary-functions",
                shown,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    let t = tokens(cx);
                    range
                        .map(|ix| div().w_full().pb(px(parts::ROW_GAP)).child(this.render_row(key, ix, current, &t, cx)).into_any_element())
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .track_scroll(&self.scroll)
        });
        let footnote =
            reading.is_some().then(|| parts::footnote(reading::FOOTNOTE, 6., &t).pb(px(10.)).text_size(px(11.5)).text_color(t.text_muted));
        let menu = self.menu.as_ref().map(|(menu, _)| dropdown::overlay(menu, cx));
        v_flex()
            .id("binary-functions-tab")
            .size_full()
            .child(top)
            .child(parts::filter_field(&self.filter, focused, Some(regex), &t))
            .children(notice)
            .when(failed, |this| {
                this.child(div().px(px(10.)).pb(px(6.)).child(state_button(
                    "binary-functions-retry",
                    Some(IconName::RotateCcw),
                    "Try again",
                    &t,
                    cx.listener(move |this, _, _, cx| this.retry(key, cx)),
                )))
            })
            .child(header)
            .child(parts::list_body().children(empty).children(list_view))
            .children(footnote)
            .children(menu)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn row(address: u64, name: Option<&str>) -> FunctionRow {
        FunctionRow { address, name: name.map(str::to_owned), ..FunctionRow::default() }
    }

    #[test]
    fn a_containers_image_is_followed_past_its_first_page() {
        let container = "c".repeat(64);
        let image = "a".repeat(64);
        let mut list = List::new(container.clone());
        // The first page names the image the engine selected in the container.
        let first = json!({
            "status": "complete", "binary_id": image, "offset": 0, "total": 3, "next_offset": 2,
            "image_selection": {"container_binary_id": container, "binary_id": image},
            "functions": [{"address": "0x10"}, {"address": "0x20"}],
        });
        let request = list.request().unwrap();
        assert_eq!(request.arguments()["binary_id"], container);
        list.accept(request.check(&first).unwrap());
        // Every later page names the image, not the container.
        let second = json!({
            "status": "complete", "binary_id": image, "offset": 2, "total": 3, "next_offset": null,
            "functions": [{"address": "0x30"}],
        });
        let request = list.request().unwrap();
        assert_eq!(request.arguments()["binary_id"], image);
        list.accept(request.check(&second).unwrap());
        assert_eq!(list.rows.iter().map(|row| row.address).collect::<Vec<_>>(), [0x10, 0x20, 0x30]);
        assert!(list.request().is_none(), "every row is loaded");
    }

    #[test]
    fn each_kind_keeps_its_functions() {
        let rows = [row(0x10, Some("open_dialog")), row(0x20, None), row(0x30, None), row(0x40, Some("detect_encoding"))];
        let partial = |address: u64| address == 0x20;
        let changed = |address: u64| address == 0x40;
        let bookmarked = |address: u64| address == 0x30 || address == 0x40;
        let marks = Marks { partial: &partial, changed: &changed, bookmarked: &bookmarked };
        let kept = |kind: Kind| rows.iter().filter(|row| keeps(kind, row, &marks)).map(|row| row.address).collect::<Vec<_>>();
        assert_eq!(kept(Kind::All).len(), 4);
        assert_eq!(kept(Kind::Named), [0x10, 0x40]);
        assert_eq!(kept(Kind::Unnamed), [0x20, 0x30]);
        // Named and unnamed split the list.
        assert_eq!(kept(Kind::Named).len() + kept(Kind::Unnamed).len(), rows.len());
        assert_eq!(kept(Kind::Partial), [0x20]);
        assert_eq!(kept(Kind::ChangedByAgents), [0x40]);
        assert_eq!(kept(Kind::Bookmarked), [0x30, 0x40]);
        // Imports and exports come from the file's tables, not these rows.
        assert!(kept(Kind::Imports).is_empty() && kept(Kind::Exports).is_empty());
    }

    #[test]
    fn the_filter_reads_names_and_addresses() {
        let named = row(0x1_4000_ca10, Some("detect_encoding"));
        let unnamed = row(0x1_4002_3ae0, None);
        assert!(row_matches(&Needle::new("ENCODING", false), &named));
        assert!(row_matches(&Needle::new("0x14000ca1", false), &named));
        assert!(row_matches(&Needle::new("14000ca1", false), &named));
        assert!(row_matches(&Needle::new("sub_140023", false), &unnamed), "the shown sub_ name");
        assert!(!row_matches(&Needle::new("sub_140023", false), &named));
        assert!(row_matches(&Needle::new("^sub_14002[0-9a-f]{4}$", true), &unnamed));
        assert!(!row_matches(&Needle::new("^detect$", true), &named));
    }
}
