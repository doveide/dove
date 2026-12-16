//! The Search tab (B2, "Search for bytes, instructions or constants"): the
//! modes Text / Bytes / Instructions / Constants, the field (with Known ⌄,
//! the engine's well-known constants, in Constants), what the mode finds,
//! `In Whole file ⌄ · N hits in M functions`, then the hits grouped by the
//! function that holds them, each with its address and instruction. A
//! click on a hit goes there.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Duration,
};

use dove_binary::{
    Client,
    wire::{
        instructions::{InstructionPage, InstructionsAt},
        search::{self, Hit, KnownConstant, Scope, SearchKind, group_by_function},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    asm,
    dropdown::{self, Item},
    fetch::{self, Source},
    paged::{self, Page, Paged},
    parts::{self, Notice},
};
use crate::{
    binary::{
        learn::Learn,
        session::{BinaryKey, BinarySession, Place, SessionEvent},
    },
    kit::{Control as _, spinner},
    pages::binary::assembly::format,
    theme::{Tokens, tokens, with_alpha},
};

/// A hit's instructions (`; `-joined) as the Assembly view writes them (B2:
/// `cmp ax, 0xfeff`, not `cmp ax,0FEFFh`). The hit gives no sizes, so a
/// bracketed address stays absolute: RIP-relative needs where it ends.
fn written(text: &str, address: u64) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, one) in text.split("; ").enumerate() {
        if index > 0 {
            out.push_str("; ");
        }
        let shown = format::Shown { text: one, address, x64: false, ..format::Shown::default() };
        out.push_str(&format::text(&format::runs(&shown, &|_| None)));
    }
    out
}

/// How long typing settles before the search runs.
const TYPING_SETTLE: Duration = Duration::from_millis(350);
/// Hits read without asking before "Show more hits".
const AUTO_HITS: usize = 64;
/// Instructions read at once for hits that came without one.
const READING: usize = 4;

/// What one search asked for.
type Query = (SearchKind, String, Scope);

/// One binary's search.
struct Binary {
    id: String,
    client: Client,
    query: Option<Query>,
    hits: Paged<Hit, Option<String>>,
    /// The engine's well-known constants, once listed.
    known: Option<Result<Vec<KnownConstant>, String>>,
    known_task: Option<Task<()>>,
    /// Each hit's instruction text, read for hits that came without one.
    instructions: HashMap<u64, Option<String>>,
    queue: VecDeque<u64>,
    reading: usize,
    /// Groups folded by their function's start.
    folded: HashSet<Option<u64>>,
}

pub struct SearchTab {
    session: Entity<BinarySession>,
    learn: Entity<Learn>,
    input: Entity<InputState>,
    kind: SearchKind,
    scopes: HashMap<SearchKind, Scope>,
    /// Each binary's query of each mode.
    filters: parts::FilterMemory<(BinaryKey, SearchKind)>,
    binaries: HashMap<BinaryKey, Binary>,
    typing: Option<Task<()>>,
    scroll: ScrollHandle,
    menu: dropdown::Open,
    /// The hit opened last, by index among the hits.
    current: Option<usize>,
    /// The document showing the hit bar, and its C view.
    bar: Option<(WeakEntity<crate::pages::binary::DocumentPanel>, Entity<crate::pages::binary::code::CodeView>)>,
    bar_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SearchTab {
    pub fn new(session: Entity<BinarySession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(SearchKind::default().placeholder()));
        let learn = Learn::of(&session, cx);
        let subscriptions = vec![
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.typed(cx),
                InputEvent::PressEnter { .. } => this.run(cx),
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
            }),
            cx.subscribe_in(&session, window, |this, _, event: &SessionEvent, window, cx| match *event {
                SessionEvent::Ready(_) | SessionEvent::Activated(_) => {
                    this.show_query(window, cx);
                    this.run(cx);
                }
                SessionEvent::Navigated(_) | SessionEvent::Selected(_) => cx.notify(),
                SessionEvent::Closed(key) => {
                    this.binaries.remove(&key);
                    this.filters.forget(|(shown, _)| *shown == key);
                }
                SessionEvent::Opened(_) | SessionEvent::Reconnected => {}
            }),
            cx.observe(&learn, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            session,
            learn,
            input,
            kind: SearchKind::default(),
            scopes: HashMap::new(),
            filters: parts::FilterMemory::new(),
            binaries: HashMap::new(),
            typing: None,
            scroll: ScrollHandle::new(),
            menu: None,
            current: None,
            bar: None,
            bar_task: None,
            _subscriptions: subscriptions,
        };
        this.show_query(window, cx);
        this
    }

    /// Search in `kind` with the keys in the field (Find a constant…,
    /// Find bytes…).
    pub fn find(&mut self, kind: SearchKind, window: &mut Window, cx: &mut Context<Self>) {
        self.set_kind(kind, window, cx);
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Put the active binary's query of the shown mode in the field.
    fn show_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.session.read(cx).active_key() {
            parts::show_filter(&mut self.filters, &self.input, (key, self.kind), window, cx);
        }
    }

    fn scope(&self) -> Scope {
        self.scopes.get(&self.kind).copied().unwrap_or_default()
    }

    fn set_kind(&mut self, kind: SearchKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.input.update(cx, |input, cx| input.set_placeholder(kind.placeholder(), window, cx));
        self.show_query(window, cx);
        self.run(cx);
    }

    fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scopes.insert(self.kind, scope);
        self.run(cx);
    }

    /// Search in `kind` for `text` now.
    pub fn search_for(&mut self, kind: SearchKind, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_kind(kind, window, cx);
        self.set_query(text, window, cx);
    }

    fn set_query(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
        self.run(cx);
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        self.typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_SETTLE).await;
            let _ = this.update(cx, |this, cx| this.run(cx));
        }));
    }

    /// Search the active binary for the field's text, unless it already
    /// has that search.
    fn run(&mut self, cx: &mut Context<Self>) {
        self.typing = None;
        let Some(source) = Source::active(&self.session, cx) else {
            return;
        };
        let query: Query = (self.kind, self.input.read(cx).value().trim().to_owned(), self.scope());
        let binary = self.binaries.entry(source.key).or_insert_with(|| Binary {
            id: source.id.clone(),
            client: source.client.clone(),
            query: None,
            hits: Paged::new(None),
            known: None,
            known_task: None,
            instructions: HashMap::new(),
            queue: VecDeque::new(),
            reading: 0,
            folded: HashSet::new(),
        });
        if self.kind == SearchKind::Constants && binary.known.is_none() && binary.known_task.is_none() {
            let client = binary.client.clone();
            let arguments = KnownConstant::list_arguments(&binary.id);
            let key = source.key;
            binary.known_task = Some(cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                let known = fetch::call(&client, "search_constants", arguments, &executor, |_| {})
                    .await
                    .and_then(|reply| KnownConstant::parse_list(&reply));
                let _ = this.update(cx, |this, cx| {
                    if let Some(binary) = this.binaries.get_mut(&key) {
                        binary.known = Some(known);
                        binary.known_task = None;
                        cx.notify();
                    }
                });
            }));
        }
        if binary.query.as_ref() == Some(&query) && binary.hits.error.is_none() {
            return;
        }
        binary.hits = Paged::new(None);
        binary.queue.clear();
        binary.folded.clear();
        binary.query = (!query.1.is_empty()).then_some(query.clone());
        self.load_more(source.key, cx);
        cx.notify();
    }

    fn load_more(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get_mut(&key) else {
            return;
        };
        let Some((kind, text, scope)) = binary.query.clone() else {
            return;
        };
        let Some(from) = binary.hits.wants().cloned() else {
            return;
        };
        let Some(arguments) = kind.arguments(&binary.id, &text, scope, from.as_deref()) else {
            return;
        };
        let parse = move |reply: &serde_json::Value| {
            let mut page = kind.parse(reply)?;
            for hit in page.hits.iter_mut().filter(|hit| hit.instruction) {
                if let Some(text) = hit.text.as_mut() {
                    *text = written(text, hit.address.unwrap_or(0));
                }
            }
            let mut notes = page.warnings;
            notes.extend(page.message);
            Ok(Page {
                rows: page.hits,
                total: page.total.map(|total| total as usize),
                next: page.next_cursor.map(Some),
                status: page.status,
                notes,
            })
        };
        let task = paged::load(cx, binary.client.clone(), kind.tool(), arguments, from, parse, move |this: &mut Self| {
            this.binaries.get_mut(&key).map(|binary| &mut binary.hits)
        });
        binary.hits.loading = Some(task);
    }

    /// Read the instructions of the hits at `addresses` that came without
    /// one.
    fn read_instructions(&mut self, key: BinaryKey, addresses: Vec<u64>, cx: &mut Context<Self>) {
        let x64 = self.session.read(cx).get(key).is_none_or(|binary| binary.is_x64());
        let Some(binary) = self.binaries.get_mut(&key) else {
            return;
        };
        for address in addresses {
            if let std::collections::hash_map::Entry::Vacant(entry) = binary.instructions.entry(address) {
                entry.insert(None);
                binary.queue.push_back(address);
            }
        }
        while binary.reading < READING {
            let Some(address) = binary.queue.pop_front() else {
                break;
            };
            binary.reading += 1;
            let client = binary.client.clone();
            let arguments = InstructionsAt { binary_id: binary.id.clone(), address, count: 1 }.arguments();
            cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                let text = fetch::call(&client, "instructions_at", arguments, &executor, |_| {})
                    .await
                    .ok()
                    .and_then(|reply| InstructionPage::parse(&reply).instructions.into_iter().find(|insn| insn.address == address))
                    .map(|insn| {
                        let target = insn.target.as_ref();
                        let shown = format::Shown {
                            text: &insn.text,
                            address,
                            size: insn.size,
                            x64,
                            target: target.map(|target| target.address),
                            target_name: target.and_then(|target| target.name.as_deref()),
                        };
                        format::text(&format::runs(&shown, &|_| None))
                    });
                let _ = this.update(cx, |this, cx| {
                    if let Some(binary) = this.binaries.get_mut(&key) {
                        binary.reading -= 1;
                        binary.instructions.insert(address, text);
                    }
                    this.read_instructions(key, Vec::new(), cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn go(&mut self, key: BinaryKey, hit: usize, cx: &mut Context<Self>) {
        let Some(row) = self.binaries.get(&key).and_then(|binary| binary.hits.rows.get(hit)) else {
            return;
        };
        let place = Place { function: row.function, address: row.address, name: row.function_name.clone().map(Into::into) };
        let binary = &self.binaries[&key];
        let more = binary.hits.next.is_some() && binary.hits.error.is_none() && binary.hits.loaded;
        let search = binary.query.as_ref().zip(row.address).map(|((_, text, _), site)| crate::binary::session::Pinned {
            site,
            name: text.clone().into(),
            detail: search::hits_count(&binary.hits.rows, binary.hits.total.map(|total| total as u64), more).into(),
        });
        self.session.update(cx, |session, cx| session.navigate_to_hit(key, place, search, cx));
        self.current = Some(hit);
        self.show_bar(key, hit, cx);
    }

    /// The previous (`-1`) or next (`1`) hit in a function, from the hit
    /// bar.
    pub(super) fn go_relative(&mut self, key: BinaryKey, by: isize, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get(&key) else {
            return;
        };
        let hits: Vec<usize> = (0..binary.hits.rows.len()).filter(|&ix| binary.hits.rows[ix].function.is_some()).collect();
        if hits.is_empty() {
            return;
        }
        let at = self.current.and_then(|current| hits.iter().position(|&ix| ix == current)).unwrap_or(0) as isize;
        let next = hits[(at + by).rem_euclid(hits.len() as isize) as usize];
        self.go(key, next, cx);
    }

    /// Put the hit bar in the document of the hit's function once it is
    /// open, and light its hit lines; take it from the document before.
    fn show_bar(&mut self, key: BinaryKey, hit: usize, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get(&key) else {
            return;
        };
        let Some((kind, query, _)) = binary.query.clone() else {
            return;
        };
        let Some(row) = binary.hits.rows.get(hit) else {
            return;
        };
        let (Some(function), Some(address)) = (row.function, row.address) else {
            return;
        };
        let in_functions: Vec<usize> = (0..binary.hits.rows.len()).filter(|&ix| binary.hits.rows[ix].function.is_some()).collect();
        let index = in_functions.iter().position(|&ix| ix == hit).unwrap_or(0);
        let total = binary.hits.total.unwrap_or(in_functions.len()).max(in_functions.len());
        let here: Vec<u64> = binary.hits.rows.iter().filter(|row| row.function == Some(function)).filter_map(|row| row.address).collect();
        let session = self.session.clone();
        self.bar_task = Some(cx.spawn(async move |this, cx| {
            // The document opens a moment after the navigation.
            for _ in 0..50 {
                let found = this
                    .update(cx, |this, cx| {
                        let panel = crate::pages::binary::documents(&session, cx).into_iter().find(|panel| {
                            let id = panel.read(cx).id(cx);
                            id.binary == key && id.function_address() == Some(function)
                        })?;
                        let document = panel.read(cx).document().view().downcast::<crate::pages::binary::FunctionDocument>().ok()?;
                        let code = document.read(cx).code().clone();
                        let search = cx.weak_entity();
                        let bar = cx.new(|cx| {
                            super::hitbar::HitBar::new(
                                search,
                                key,
                                code.clone(),
                                kind,
                                query.clone(),
                                (index, total, address),
                                here.clone(),
                                cx,
                            )
                        });
                        if let Some((previous, previous_code)) = this.bar.take()
                            && previous.entity_id() != panel.entity_id()
                        {
                            if let Some(previous) = previous.upgrade() {
                                previous.update(cx, |previous, cx| previous.set_bar(None, cx));
                            }
                            previous_code.update(cx, |code, cx| code.clear_decorations(crate::pages::binary::code::Source::Search, cx));
                        }
                        panel.update(cx, |panel, cx| {
                            panel.set_bar(Some(crate::pages::binary::ContextBar { view: bar.into(), replaces_breadcrumb: false }), cx)
                        });
                        this.bar = Some((panel.downgrade(), code));
                        Some(())
                    })
                    .ok()
                    .flatten();
                if found.is_some() {
                    return;
                }
                cx.background_executor().timer(Duration::from_millis(100)).await;
            }
        }));
    }

    fn toggle_group(&mut self, key: BinaryKey, function: Option<u64>, cx: &mut Context<Self>) {
        if let Some(binary) = self.binaries.get_mut(&key)
            && !binary.folded.remove(&function)
        {
            binary.folded.insert(function);
        }
        cx.notify();
    }

    fn open_scope_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let current = self.scope();
        let items = self
            .kind
            .scopes()
            .iter()
            .map(|&scope| {
                let this = this.clone();
                Item::new(scope.label()).checked(scope == current).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.set_scope(scope, cx));
                })
            })
            .collect();
        let below = point(position.x - px(4.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 200., below, window, cx));
        cx.notify();
    }

    fn open_known_menu(&mut self, key: BinaryKey, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get(&key) else {
            return;
        };
        let typed = self.input.read(cx).value().trim().to_owned();
        let items: Vec<Item> = match &binary.known {
            Some(Ok(known)) => known
                .iter()
                .map(|constant| {
                    let this = cx.weak_entity();
                    let name = constant.name.clone();
                    Item::new(constant.name.clone()).checked(typed == constant.name).on_select(move |window, cx| {
                        let _ = this.update(cx, |this, cx| this.set_query(&name, window, cx));
                    })
                })
                .collect(),
            Some(Err(message)) => vec![Item::new(message.clone())],
            None => vec![Item::new("Listing the known constants…")],
        };
        let at = point(position.x - px(180.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 220., at, window, cx));
        cx.notify();
    }

    fn render_results(&mut self, key: BinaryKey, current: Option<u64>, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(binary) = self.binaries.get(&key) else {
            return Vec::new();
        };
        let groups = group_by_function(&binary.hits.rows);
        let wanted: Vec<u64> = binary
            .hits
            .rows
            .iter()
            .filter(|hit| hit.text.is_none() && hit.function.is_some())
            .filter_map(|hit| hit.address)
            .filter(|address| !binary.instructions.contains_key(address))
            .collect();
        let learn = self.learn.read(cx);
        let mut elements = Vec::with_capacity(groups.len());
        for (group_ix, group) in groups.iter().enumerate() {
            let folded = binary.folded.contains(&group.function);
            let name = group.name.clone().unwrap_or_else(|| match group.function {
                Some(start) => format!("sub_{start:x}"),
                None => "Outside any function".to_owned(),
            });
            let named = group.name.is_some();
            let changed = group.function.is_some_and(|start| learn.changed_by_agent(key, start));
            let function = group.function;
            let header = h_flex()
                .id(("binary-search-group", group_ix))
                .control(accesskit::Role::Button, format!("{name}, {} hits", group.hits.len()), t)
                .aria_expanded(!folded)
                .w_full()
                .h(px(24.))
                .px(px(8.))
                .gap(px(6.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x0a)))
                .child(
                    Icon::new(if folded { IconName::ChevronRight } else { IconName::ChevronDown })
                        .flex_none()
                        .size(px(11.))
                        .text_color(t.text_muted),
                )
                .child(Icon::new(IconName::SquareFunction).flex_none().size(px(13.)).text_color(t.text_muted))
                .child(parts::name_cell(name, if named { t.text } else { t.text_secondary }, false))
                .when(changed, |this| this.child(Icon::new(IconName::Pencil).flex_none().size(px(10.)).text_color(t.pink)))
                .child(div().flex_1())
                .child(parts::count_cell(group.hits.len().to_string(), t))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(key, function, cx)));
            let hits = (!folded).then(|| {
                group.hits.iter().map(|&ix| {
                    let hit = &binary.hits.rows[ix];
                    let selected = hit.address.is_some() && hit.address == current;
                    let text = hit.text.clone().or_else(|| hit.address.and_then(|address| binary.instructions.get(&address)?.clone()));
                    let shown: AnyElement = match (text, &hit.bytes, &hit.label) {
                        (Some(text), _, _) => div().min_w_0().truncate().child(asm::styled(&text, t)).into_any_element(),
                        (None, Some(bytes), _) => {
                            div().min_w_0().truncate().text_color(t.code_text).child(bytes.clone()).into_any_element()
                        }
                        (None, None, Some(label)) => {
                            div().min_w_0().truncate().text_color(t.syntax.literal).child(format!("\"{label}\"")).into_any_element()
                        }
                        (None, None, None) => spinner(10., t.text_faint).into_any_element(),
                    };
                    h_flex()
                        .id(("binary-search-hit", ix))
                        .control(
                            accesskit::Role::ListItem,
                            hit.address.map_or_else(|| "hit".to_owned(), |address| format!("{address:x}")),
                            t,
                        )
                        .aria_selected(selected)
                        .w_full()
                        .h(px(22.))
                        .pl(px(34.))
                        .pr(px(8.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(15.))
                        .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
                        .when(!selected, |this| this.hover(|this| this.bg(t.veil(0x0a))))
                        .child(
                            div()
                                .flex_none()
                                .w(px(76.))
                                .text_size(px(11.))
                                .text_color(if selected { t.syntax.address_selected } else { t.syntax.address })
                                .child(hit.address.map_or_else(|| "file".to_owned(), |address| format!("{address:x}"))),
                        )
                        .child(shown)
                        .on_click(cx.listener(move |this, _, _, cx| this.go(key, ix, cx)))
                        .into_any_element()
                })
            });
            elements.push(v_flex().w_full().gap(px(1.)).child(header).children(hits.into_iter().flatten()).into_any_element());
        }
        self.read_instructions(key, wanted, cx);
        elements
    }
}

impl Render for SearchTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(key) = self.session.read(cx).active_key() else {
            return div().into_any_element();
        };
        let current = self.session.read(cx).active().and_then(|binary| binary.place.as_ref()?.address);
        let this = cx.weak_entity();
        let options: Vec<(SearchKind, SharedString)> = SearchKind::ALL.iter().map(|kind| (*kind, kind.label().into())).collect();
        let modes = h_flex().flex_none().w_full().py(px(6.)).px(px(10.)).child(parts::segments(
            "binary-search-modes",
            &options,
            self.kind,
            &t,
            move |kind, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_kind(kind, window, cx));
            },
        ));
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let known = (self.kind == SearchKind::Constants).then(|| {
            h_flex()
                .id("binary-search-known")
                .control(accesskit::Role::Button, "Known constants", &t)
                .flex_none()
                .gap(px(3.))
                .cursor_pointer()
                .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("Known"))
                .child(Icon::new(IconName::ChevronDown).size(px(10.)).text_color(t.text_muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| this.open_known_menu(key, event.position, window, cx)),
                )
                .into_any_element()
        });
        let field = parts::filter_field(&self.input, focused, known, &t).font_family(t.mono_font.clone());
        let hint = div()
            .flex_none()
            .w_full()
            .px(px(14.))
            .pb(px(6.))
            .text_size(px(11.))
            .line_height(px(16.))
            .text_color(t.text_faint)
            .child(self.kind.hint());
        let Some(binary) = self.binaries.get(&key) else {
            return v_flex().size_full().child(modes).child(field).child(hint).into_any_element();
        };
        // A page the engine cut short (its time budget) may hold no hits
        // yet: the search goes on until a screenful is found or it ends.
        let pending = binary.hits.next.is_some() && binary.hits.error.is_none() && binary.hits.loaded && binary.hits.rows.len() < AUTO_HITS;
        if pending {
            self.load_more(key, cx);
        }
        let Some(binary) = self.binaries.get(&key) else {
            return div().into_any_element();
        };
        let hits = &binary.hits;
        let searched = binary.query.is_some();
        let more = hits.next.is_some() && hits.error.is_none() && hits.loaded;
        let count = if !searched {
            String::new()
        } else if !hits.loaded || pending {
            "Searching…".to_owned()
        } else {
            search::hits_text(&hits.rows, hits.total.map(|total| total as u64), more)
        };
        // The composer's chip names the search you went to a hit of: its
        // count follows the hits as pages come in.
        if let Some((_, text, _)) = binary.query.as_ref().filter(|_| hits.loaded && !pending)
            && self.session.read(cx).get(key).and_then(|binary| binary.pinned.as_ref()).is_some_and(|pinned| pinned.name.as_ref() == text)
        {
            let detail = search::hits_count(&hits.rows, hits.total.map(|total| total as u64), more);
            self.session.update(cx, |session, cx| session.refresh_pin(key, text, detail.into(), cx));
        }
        let scope = h_flex()
            .flex_none()
            .w_full()
            .px(px(14.))
            .pb(px(8.))
            .gap(px(6.))
            .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("In"))
            .child(
                h_flex()
                    .id("binary-search-scope")
                    .control(accesskit::Role::Button, format!("In {}", self.scope().label()), &t)
                    .gap(px(4.))
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(t.veil(0x1f))
                    .cursor_pointer()
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_secondary).child(self.scope().label()))
                    .child(Icon::new(IconName::ChevronDown).size(px(10.)).text_color(t.text_muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| this.open_scope_menu(event.position, window, cx)),
                    ),
            )
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(count));
        let notice = match (&hits.error, &hits.preparing) {
            (Some(error), _) => Some(parts::notice("binary-search-notice", Notice::Failed(error.clone()), &t)),
            (None, Some(preparing)) => Some(parts::notice(
                "binary-search-notice",
                Notice::Preparing(fetch::preparing_text(Some(preparing), "the search index")),
                &t,
            )),
            (None, None) if !hits.notes.is_empty() && !pending => {
                Some(parts::notice("binary-search-notice", Notice::Partial(hits.notes.clone()), &t))
            }
            _ => None,
        };
        let empty = (searched && hits.loaded && !more && hits.rows.is_empty() && hits.error.is_none())
            .then(|| parts::footnote("Nothing found.", 4., &t));
        let results = self.render_results(key, current, &t, cx);
        let load_more = (more && !pending).then(|| {
            div()
                .id("binary-search-more")
                .px(px(8.))
                .py(px(4.))
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(t.blue)
                .child("Show more hits")
                .on_click(cx.listener(move |this, _, _, cx| this.load_more(key, cx)))
        });
        let menu = self.menu.as_ref().map(|(menu, _)| dropdown::overlay(menu, cx));
        v_flex()
            .id("binary-search-tab")
            .size_full()
            .child(modes)
            .child(field)
            .child(hint)
            .child(scope)
            .children(notice)
            .children(empty)
            .child(
                div()
                    .id("binary-search-results")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(v_flex().w_full().px(px(6.)).gap(px(4.)).children(results).children(load_more)),
            )
            .children(menu)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    /// B2's hit rows read as the Assembly view writes them; a hit of two
    /// instructions keeps both, and a bracketed address without a size
    /// stays the address it is.
    #[test]
    fn hits_are_written_as_assembly_writes_them() {
        assert_eq!(written("mov word ptr [rsp+30h],0FEFFh", 0x14000d3a1), "mov word [rsp+0x30], 0xfeff");
        assert_eq!(written("cmp eax,0FEFFh; je 14000CB4Bh", 0x14000ca62), "cmp eax, 0xfeff; je loc_14000cb4b");
        assert_eq!(written("mov ebx,[140035638h]", 0x14000ca3d), "mov ebx, [0x140035638]");
    }
}
