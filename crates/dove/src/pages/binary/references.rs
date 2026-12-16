//! The References tab of the bottom panel. What it lists depends on what
//! it was asked about:
//!
//! - a function (the session's, or one [`show_for`] names): who calls it,
//!   each call site with its line of C (`callers`, the line from the
//!   caller's `decompile`), and what it calls with import tags and site
//!   counts (`callees`): frame A3 (215502);
//! - a string ([`show_string`]): the code that uses it, each use with its
//!   line, and the strings beside it in its section (`xrefs`,
//!   `search_strings`): B1 (225468);
//! - another address ([`show_for`]): what refers to it (`xrefs`);
//! - a vtable slot ([`show_slot`]): the calls through it, derived (see
//!   `dove_binary::wire::slots`): B5 (230609).
//!
//! Sites are read from the file; which function holds each one, and a
//! slot call's class, are inferred, and the hint under a list says so. A
//! click or Enter goes to a row's place through the session, so Back
//! returns; ↑ and ↓ move between rows.

pub(super) mod ask;
pub(super) mod code;
pub(super) mod rows;

use std::collections::HashMap;

use dove_binary::wire::{
    calls::{CallDirection, CallPage, CallRow},
    class::{self, ClassReply},
    references::{self as xref_wire, XrefKind, XrefPage, XrefRow, XrefTarget},
    search::HitPage,
    slots::{self, Slot, SlotSite, Tie},
    strings::StringPage,
    text,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use self::ask::{Active, Fetch, Listing, Page, ask};
use self::code::{CodeState, ExcerptState, FunctionCode};
use self::rows::Pencil;
use super::bottom::{self, Tool};
use crate::{
    binary::{
        learn::{self, Learn},
        session::{BinaryKey, BinarySession, Place, SessionEvent},
    },
    theme::{Tokens, tokens},
};

/// Lists kept for subjects visited before, at most.
const CACHE: usize = 64;
/// Strings shown beside a string.
const NEAR: usize = 3;
/// Pages of one slot pattern searched, at most.
const SLOT_PAGES: usize = 4;

/// A vtable slot, as the class document names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SlotSubject {
    pub class: SharedString,
    /// The slot's index (0 is the first).
    pub index: u32,
    /// The byte offset a call through the slot adds to the table pointer.
    pub offset: u64,
    /// The function the class's table holds there.
    pub target: Option<u64>,
}

/// What the tab lists.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Subject {
    /// Callers and callees of a function, by its start.
    Function {
        address: u64,
        name: Option<SharedString>,
    },
    /// What refers to an address that is not a function's start.
    Address {
        address: u64,
        name: Option<SharedString>,
    },
    /// The code that uses a string.
    String {
        address: u64,
        text: SharedString,
    },
    Slot(SlotSubject),
}

/// Where the tab's subject comes from.
#[derive(Clone, Debug, PartialEq)]
enum Pin {
    /// The session's function.
    Follow,
    /// An address [`show_for`] named, not yet known to be a function.
    Lookup {
        address: u64,
        name: Option<SharedString>,
    },
    Pinned(Subject),
}

/// The strings beside a string in its section.
#[derive(Clone, Debug, Default)]
struct Near {
    section: Option<SharedString>,
    rows: Vec<(u64, SharedString)>,
    fetch: Fetch,
}

/// The calls through a slot found so far.
#[derive(Clone, Debug, Default)]
struct SlotSearch {
    /// The classes whose objects use the table.
    classes: Vec<String>,
    /// Candidate loads by the function holding them, with its name.
    candidates: HashMap<u64, (Option<SharedString>, Vec<u64>)>,
    /// Patterns still being searched.
    searching: usize,
    failed: Option<SharedString>,
}

/// A row the keys move between: where Enter goes.
#[derive(Clone, Debug, PartialEq)]
enum Go {
    Place(Place),
    /// Another string: the tab lists its users.
    String(u64, SharedString),
    /// A call inside the shown function: the selection moves there.
    Select(u64),
}

/// A row of a function list: a site, the function holding it and its
/// excerpt.
struct SiteRow {
    site: u64,
    function: Option<u64>,
    name: SharedString,
    named: bool,
    /// What the line refers to, to find a line that does not cite the site.
    names: Option<u64>,
    tag: Option<SharedString>,
    tip: Option<SharedString>,
}

pub struct ReferencesView {
    session: Entity<BinarySession>,
    code: Entity<FunctionCode>,
    learn: Entity<Learn>,
    focus: FocusHandle,
    key: Option<BinaryKey>,
    pin: Pin,
    /// The subject shown.
    subject: Option<Subject>,
    callers: Listing<CallRow>,
    callees: Listing<CallRow>,
    users: Listing<XrefRow>,
    near: Near,
    slot: SlotSearch,
    cache: HashMap<(BinaryKey, Subject), (Listing<CallRow>, Listing<CallRow>, Listing<XrefRow>)>,
    /// The row the keys moved to, in [`Self::targets`].
    cursor: Option<usize>,
    /// The address [`show_for`] is finding out about.
    looking_up: Option<u64>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// The References view of each session, so other parts can point it at a
/// subject.
#[derive(Default)]
struct Views(HashMap<EntityId, WeakEntity<ReferencesView>>);

impl Global for Views {}

/// Bring References forward on what refers to `address` in `key` (a
/// function: its callers and callees; anything else: its references),
/// without moving the place.
pub fn show_for(
    session: &Entity<BinarySession>,
    key: BinaryKey,
    address: u64,
    name: Option<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    point(session, key, Pin::Lookup { address, name }, window, cx);
}

/// Bring References forward on the code that uses the string at `address`
/// (`text` as the list shows it: `L"UTF-8 with BOM"`).
pub fn show_string(session: &Entity<BinarySession>, key: BinaryKey, address: u64, text: SharedString, window: &mut Window, cx: &mut App) {
    point(session, key, Pin::Pinned(Subject::String { address, text }), window, cx);
}

/// Bring References forward on the calls through a vtable slot.
pub fn show_slot(session: &Entity<BinarySession>, key: BinaryKey, slot: SlotSubject, window: &mut Window, cx: &mut App) {
    point(session, key, Pin::Pinned(Subject::Slot(slot)), window, cx);
}

fn point(session: &Entity<BinarySession>, key: BinaryKey, pin: Pin, window: &mut Window, cx: &mut App) {
    bottom::show_tool(session, Tool::References, None, window, cx);
    let view = cx.try_global::<Views>().and_then(|views| views.0.get(&session.entity_id())).and_then(WeakEntity::upgrade);
    if let Some(view) = view {
        view.update(cx, |view, cx| view.pin(key, pin, cx));
    }
}

impl ReferencesView {
    pub fn new(session: Entity<BinarySession>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code = cx.new(|cx| FunctionCode::new(session.clone(), cx));
        let learn = Learn::of(&session, cx);
        let subscriptions = vec![
            cx.subscribe(&session, |this, _, event: &SessionEvent, cx| this.session_event(*event, cx)),
            cx.observe(&code, |_, _, cx| cx.notify()),
            cx.observe(&learn, |_, _, cx| cx.notify()),
        ];
        let id = session.entity_id();
        let me = cx.entity().downgrade();
        cx.default_global::<Views>().0.insert(id, me);
        let mut this = Self {
            session,
            code,
            learn,
            focus: cx.focus_handle(),
            key: None,
            pin: Pin::Follow,
            subject: None,
            callers: Listing::default(),
            callees: Listing::default(),
            users: Listing::default(),
            near: Near::default(),
            slot: SlotSearch::default(),
            cache: HashMap::new(),
            cursor: None,
            looking_up: None,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this
    }

    fn session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Closed(key) => {
                self.cache.retain(|(at, _), _| *at != key);
                if self.key == Some(key) {
                    self.pin = Pin::Follow;
                }
            }
            SessionEvent::Activated(_) => self.pin = Pin::Follow,
            // A pinned list stays while the user walks its rows; going
            // anywhere else follows the session again.
            SessionEvent::Navigated(key) | SessionEvent::Selected(key) => {
                let address = self.session.read(cx).get(key).and_then(|binary| binary.place.as_ref()?.address);
                if !matches!(self.pin, Pin::Follow) && !self.holds(address, cx) {
                    self.pin = Pin::Follow;
                }
            }
            _ => {}
        }
        self.sync(cx);
    }

    /// Whether `address` is the pinned subject or one of its rows' sites.
    fn holds(&self, address: Option<u64>, cx: &App) -> bool {
        let Some(address) = address else {
            return false;
        };
        match &self.pin {
            Pin::Follow => true,
            Pin::Lookup { address: at, .. } => *at == address,
            Pin::Pinned(subject) => {
                let own = match subject {
                    Subject::Function { address, .. } | Subject::Address { address, .. } | Subject::String { address, .. } => {
                        Some(*address)
                    }
                    Subject::Slot(slot) => slot.target,
                };
                own == Some(address)
                    || self.users.rows.iter().any(|row| row.site == Some(address))
                    || self.callers.rows.iter().any(|row| row.call_sites.contains(&address))
                    || self.near.rows.iter().any(|(near, _)| *near == address)
                    || self.slot_sites(self.key.unwrap_or_default(), cx).iter().any(|(_, _, site)| site.site == address)
            }
        }
    }

    fn pin(&mut self, key: BinaryKey, pin: Pin, cx: &mut Context<Self>) {
        if self.session.read(cx).active_key() != Some(key) {
            self.session.update(cx, |session, cx| session.activate(key, cx));
        }
        self.pin = pin;
        self.sync(cx);
    }

    /// The subject the pin and the session make, and the lists for it.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let active = Active::of(&self.session, cx);
        let key = active.as_ref().map(|active| active.key);
        let subject = match (self.pin.clone(), &active) {
            (_, None) => None,
            (Pin::Follow, Some(active)) => {
                active.place.function.map(|address| Subject::Function { address, name: active.place.name.clone() })
            }
            // Asked once; the answer pins the subject and syncs again.
            (Pin::Lookup { address, name }, Some(_)) => {
                self.lookup(address, name, cx);
                return;
            }
            (Pin::Pinned(subject), Some(_)) => Some(subject),
        };
        if key == self.key && subject == self.subject {
            cx.notify();
            return;
        }
        if let (Some(old_key), Some(old)) = (self.key, self.subject.take())
            && self.callers.finished() | self.users.finished()
        {
            if self.cache.len() >= CACHE {
                self.cache.clear();
            }
            let lists = (std::mem::take(&mut self.callers), std::mem::take(&mut self.callees), std::mem::take(&mut self.users));
            self.cache.insert((old_key, old), lists);
        }
        self.key = key;
        self.subject = subject.clone();
        self.cursor = None;
        self.tasks.clear();
        self.near = Near::default();
        self.slot = SlotSearch::default();
        let cached = key.zip(subject.clone()).and_then(|at| self.cache.remove(&at));
        match cached {
            Some((callers, callees, users)) => {
                (self.callers, self.callees, self.users) = (callers, callees, users);
                self.want_excerpts(cx);
            }
            None => {
                self.callers = Listing::default();
                self.callees = Listing::default();
                self.users = Listing::default();
                match &subject {
                    Some(Subject::Function { .. }) => {
                        for direction in CallDirection::ALL {
                            self.fetch_calls(direction, 0, cx);
                        }
                    }
                    Some(Subject::Address { .. } | Subject::String { .. }) => self.fetch_users(0, cx),
                    _ => {}
                }
            }
        }
        match &subject {
            Some(Subject::String { address, .. }) => self.fetch_near(*address, cx),
            Some(Subject::Slot(slot)) => self.search_slot(slot.clone(), cx),
            _ => {}
        }
        cx.notify();
    }

    /// Whether `address` starts a function: its callers and callees, else
    /// its references.
    fn lookup(&mut self, address: u64, name: Option<SharedString>, cx: &mut Context<Self>) {
        let Some(active) = Active::of(&self.session, cx) else {
            return;
        };
        if self.looking_up == Some(address) {
            return;
        }
        self.looking_up = Some(address);
        let arguments = dove_binary::wire::instructions::FunctionAt { binary: active.binary(), address }.arguments();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let reply = ask(&this, cx, &active.client, "function_at", arguments, |_, _, _| {}).await;
            let entry = reply.as_ref().ok().filter(|reply| reply["match"] == "entry").is_some();
            let _ = this.update(cx, |this, cx| {
                this.looking_up = None;
                if this.pin != (Pin::Lookup { address, name: name.clone() }) {
                    return;
                }
                let subject = if entry { Subject::Function { address, name } } else { Subject::Address { address, name } };
                this.pin = Pin::Pinned(subject);
                this.sync(cx);
            });
        }));
    }

    fn calls_mut(&mut self, direction: CallDirection) -> &mut Listing<CallRow> {
        match direction {
            CallDirection::Callers => &mut self.callers,
            CallDirection::Callees => &mut self.callees,
        }
    }

    /// Read the page at `offset` of the function's callers or callees.
    fn fetch_calls(&mut self, direction: CallDirection, offset: usize, cx: &mut Context<Self>) {
        let (Some(active), Some(Subject::Function { address, .. })) = (Active::of(&self.session, cx), self.subject.clone()) else {
            return;
        };
        let subject = self.subject.clone();
        let arguments = direction.arguments(&active.binary(), address, offset);
        self.calls_mut(direction).fetch = Fetch::Loading;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let still = subject.clone();
            let waiting = move |this: &mut Self, preparing, cx: &mut Context<Self>| {
                if this.subject == still {
                    this.calls_mut(direction).fetch = Fetch::Waiting(preparing);
                    cx.notify();
                }
            };
            let reply = ask(&this, cx, &active.client, direction.tool(), arguments, waiting).await;
            let _ = this.update(cx, |this, cx| {
                if this.subject != subject {
                    return;
                }
                let listing = this.calls_mut(direction);
                match reply.and_then(|reply| CallPage::parse(&reply, direction).map_err(SharedString::from)) {
                    Ok(page) => listing.receive(
                        offset,
                        Page {
                            rows: page.rows,
                            status: page.status,
                            total: page.total,
                            next: page.next_offset,
                            note: page.note.or(page.message),
                            reasons: page.partial_reasons,
                        },
                    ),
                    Err(message) => listing.fetch = Fetch::Failed(message),
                }
                if direction == CallDirection::Callees {
                    order_callees(&mut listing.rows);
                }
                this.want_excerpts(cx);
                cx.notify();
            });
        }));
    }

    /// Read the page at `offset` of what refers to the address or string.
    fn fetch_users(&mut self, offset: usize, cx: &mut Context<Self>) {
        let address = match &self.subject {
            Some(Subject::Address { address, .. } | Subject::String { address, .. }) => *address,
            _ => return,
        };
        let Some(active) = Active::of(&self.session, cx) else {
            return;
        };
        let subject = self.subject.clone();
        let arguments = XrefTarget::Address(address).arguments(&active.binary(), offset, xref_wire::PAGE);
        self.users.fetch = Fetch::Loading;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let still = subject.clone();
            let waiting = move |this: &mut Self, preparing, cx: &mut Context<Self>| {
                if this.subject == still {
                    this.users.fetch = Fetch::Waiting(preparing);
                    cx.notify();
                }
            };
            let reply = ask(&this, cx, &active.client, "xrefs", arguments, waiting).await;
            let _ = this.update(cx, |this, cx| {
                if this.subject != subject {
                    return;
                }
                match reply.and_then(|reply| XrefPage::parse(&reply).map_err(SharedString::from)) {
                    Ok(page) => this.users.receive(
                        offset,
                        Page {
                            rows: page.rows,
                            status: page.status,
                            total: page.total,
                            next: page.next_offset,
                            note: page.note.or(page.message),
                            reasons: page.partial_reasons,
                        },
                    ),
                    Err(message) => this.users.fetch = Fetch::Failed(message),
                }
                this.want_excerpts(cx);
                cx.notify();
            });
        }));
    }

    /// The strings beside the one at `address`: the index lists strings by
    /// address, so its neighbours sit at the ordinals around its own.
    fn fetch_near(&mut self, address: u64, cx: &mut Context<Self>) {
        let Some(active) = Active::of(&self.session, cx) else {
            return;
        };
        let subject = self.subject.clone();
        self.near.fetch = Fetch::Loading;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let own = json!({"binary_id": active.binary_id, "address": dove_binary::wire::hex(address), "limit": 1});
            let found = ask(&this, cx, &active.client, "search_strings", own, |_, _, _| {}).await;
            let own = found.as_ref().ok().and_then(|reply| reply["strings"].as_array()?.first().cloned());
            let ordinal = own.as_ref().and_then(|own| own["ordinal"].as_u64()).map(|ordinal| ordinal as usize);
            let section = own.as_ref().and_then(|own| own["section"].as_str().map(text::label));
            let around = match ordinal {
                Some(ordinal) => {
                    let start = ordinal.saturating_sub(NEAR);
                    let arguments = json!({"binary_id": active.binary_id, "offset": start, "limit": 2 * NEAR + 1});
                    Some(ask(&this, cx, &active.client, "search_strings", arguments, |_, _, _| {}).await)
                }
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                if this.subject != subject {
                    return;
                }
                let page = around.and_then(Result::ok).and_then(|reply| StringPage::parse(&reply).ok());
                let mut rows: Vec<(u64, SharedString)> = page
                    .map(|page| {
                        page.rows
                            .into_iter()
                            .filter(|row| row.address.is_some_and(|at| at != address) && row.section.as_deref().map(text::label) == section)
                            .filter_map(|row| Some((row.address?, SharedString::from(literal(&row.encoding, &row.text)))))
                            .collect()
                    })
                    .unwrap_or_default();
                // The closest ones, in address order.
                rows.sort_by_key(|(at, _)| at.abs_diff(address));
                rows.truncate(NEAR);
                rows.sort_by_key(|(at, _)| *at);
                this.near = Near { section: section.map(Into::into), rows, fetch: Fetch::Done };
                cx.notify();
            });
        }));
    }

    /// Find the calls through a slot: the slot's derived classes, then the
    /// candidate loads, then each candidate's function's virtual calls
    /// (read by [`FunctionCode`] as the rows show).
    fn search_slot(&mut self, subject: SlotSubject, cx: &mut Context<Self>) {
        let Some(active) = Active::of(&self.session, cx) else {
            return;
        };
        let architecture =
            self.session.read(cx).get(active.key).and_then(|binary| binary.facts.as_ref().map(|facts| facts.architecture.to_lowercase()));
        let aarch64 = architecture.as_deref().is_some_and(|arch| arch.contains("arm64") || arch.contains("aarch64"));
        let narrow = architecture.as_deref().is_some_and(|arch| matches!(arch, "x86" | "i386" | "arm" | "arm32"));
        let entry_size = if narrow { 4 } else { 8 };
        let pin = self.subject.clone();
        self.slot.classes = vec![subject.class.to_string()];
        let slot = Slot {
            index: u32::try_from(subject.offset / entry_size).unwrap_or(subject.index),
            entry_size: entry_size as u32,
            classes: Vec::new(),
            aarch64,
        };
        let patterns = slot.patterns();
        self.slot.searching = patterns.len() + 1;
        // The classes deriving from it use its table's slots too.
        let arguments = class::arguments(&active.binary_id, &subject.class, 0);
        let client = active.client.clone();
        let still = pin.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let reply = ask(&this, cx, &client, "read_class", arguments, |_, _, _| {}).await;
            let derived = match reply.map(|reply| ClassReply::parse(&reply)) {
                Ok(Ok(ClassReply::Found(class))) => class.derived.clone(),
                _ => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                if this.subject == still {
                    this.slot.classes.extend(derived);
                    this.slot.searching -= 1;
                    cx.notify();
                }
            });
        }));
        for pattern in patterns {
            let (active, pin) = (active.clone(), pin.clone());
            self.tasks.push(cx.spawn(async move |this, cx| {
                let mut cursor: Option<String> = None;
                let mut failed = None;
                for _ in 0..SLOT_PAGES {
                    let arguments = Slot::arguments(&active.binary(), &pattern, cursor.as_deref());
                    let page = ask(&this, cx, &active.client, "search_instructions", arguments, |_, _, _| {})
                        .await
                        .and_then(|reply| HitPage::parse(&reply).map_err(SharedString::from));
                    let page = match page {
                        Ok(page) => page,
                        Err(message) => {
                            failed = Some(message);
                            break;
                        }
                    };
                    let next = page.next_cursor.clone();
                    let _ = this.update(cx, |this, cx| {
                        if this.subject != pin {
                            return;
                        }
                        for hit in page.hits {
                            let (Some(load), Some(function)) = (hit.address, hit.function) else {
                                continue;
                            };
                            let entry = this
                                .slot
                                .candidates
                                .entry(function)
                                .or_insert_with(|| (hit.function_name.clone().map(Into::into), Vec::new()));
                            if !entry.1.contains(&load) {
                                entry.1.push(load);
                            }
                            this.code.update(cx, |code, cx| code.want(active.key, function, cx));
                        }
                        cx.notify();
                    });
                    match next {
                        Some(next) => cursor = Some(next),
                        None => break,
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    if this.subject == pin {
                        this.slot.searching -= 1;
                        // A pattern this file's code can't have (an
                        // architecture's form) is not a failure.
                        if this.slot.failed.is_none() && this.slot.candidates.is_empty() {
                            this.slot.failed = failed.filter(|message| !message.contains("unsupported"));
                        }
                        cx.notify();
                    }
                });
            }));
        }
    }

    /// The calls through the slot found so far: (function, its name, site).
    fn slot_sites(&self, key: BinaryKey, cx: &App) -> Vec<(u64, Option<SharedString>, SlotSite)> {
        let Some(Subject::Slot(subject)) = &self.subject else {
            return Vec::new();
        };
        let entry_size = if subject.index > 0 { (subject.offset / u64::from(subject.index)).max(1) } else { 8 };
        let slot = Slot {
            index: u32::try_from(subject.offset / entry_size).unwrap_or(subject.index),
            entry_size: entry_size as u32,
            classes: self.slot.classes.clone(),
            aarch64: false,
        };
        let mut found: Vec<(u64, Option<SharedString>, SlotSite)> = Vec::new();
        for (function, (name, loads)) in &self.slot.candidates {
            if let Some(decompiled) = self.code.read(cx).decompiled(key, *function) {
                for site in slots::sites(&slot, loads, &decompiled.calls) {
                    found.push((*function, name.clone(), site));
                }
            }
        }
        found.sort_by_key(|(_, _, site)| (site.tie, site.site));
        found
    }

    /// Ask for the code of every listed function, for the rows' lines.
    fn want_excerpts(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key else {
            return;
        };
        let mut functions: Vec<u64> = self.callers.rows.iter().filter(|row| row.navigable).filter_map(|row| row.address).collect();
        functions.extend(self.users.rows.iter().filter(|row| row.kind.is_code()).filter_map(|row| row.function));
        self.code.update(cx, |code, cx| {
            for function in functions {
                code.want(key, function, cx);
            }
        });
    }

    fn go(&mut self, go: Go, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.key else {
            return;
        };
        match go {
            Go::Place(place) => self.session.update(cx, |session, cx| session.navigate(key, place, cx)),
            Go::Select(address) => self.session.update(cx, |session, cx| session.select(key, address, cx)),
            Go::String(address, text) => {
                self.session.update(cx, |session, cx| session.select(key, address, cx));
                let session = self.session.clone();
                show_string(&session, key, address, text, window, cx);
            }
        }
    }

    /// Where each row goes, in the order the keys walk them.
    fn targets(&self, cx: &App) -> Vec<Go> {
        let key = self.key.unwrap_or_default();
        match &self.subject {
            Some(Subject::Function { .. }) => {
                let mut targets: Vec<Go> = self.callers.rows.iter().filter_map(caller_go).collect();
                targets.extend(self.callees.rows.iter().filter_map(callee_go));
                targets
            }
            Some(Subject::Address { .. } | Subject::String { .. }) => {
                let mut targets: Vec<Go> = self.users.rows.iter().filter_map(user_go).collect();
                targets.extend(self.near.rows.iter().map(|(address, text)| Go::String(*address, text.clone())));
                targets
            }
            Some(Subject::Slot(_)) => self
                .slot_sites(key, cx)
                .into_iter()
                .map(|(function, name, site)| Go::Place(Place { function: Some(function), address: Some(site.site), name }))
                .collect(),
            None => Vec::new(),
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.targets(cx);
        if targets.is_empty() {
            return;
        }
        let last = targets.len() - 1;
        match event.keystroke.key.as_str() {
            "down" => self.cursor = Some(self.cursor.map_or(0, |at| (at + 1).min(last))),
            "up" => self.cursor = Some(self.cursor.map_or(0, |at| at.saturating_sub(1))),
            "enter" => {
                if let Some(go) = self.cursor.and_then(|at| targets.get(at).cloned()) {
                    self.go(go, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Whether the row going to `go` is the selected one: the keys' row,
    /// or else the one at the session's selected address.
    fn selected(&self, go: &Go, targets: &[Go], at: Option<u64>) -> bool {
        match self.cursor {
            Some(cursor) => targets.get(cursor) == Some(go),
            None => match go {
                Go::Place(place) => {
                    place.address.is_some() && place.address == at && !matches!(self.subject, Some(Subject::Function { .. }))
                }
                _ => false,
            },
        }
    }

    /// How the name of `function` is marked: yours (blue), an agent's
    /// waiting for you (pink).
    fn pencil(&self, function: Option<u64>, cx: &App) -> Pencil {
        let (Some(key), Some(function)) = (self.key, function) else {
            return Pencil::None;
        };
        let learn = self.learn.read(cx);
        if learn.renamed(key, &learn::Token::Function(function)).is_some() {
            Pencil::Agent
        } else if learn.renamed_by_you(key, function) {
            Pencil::Yours
        } else {
            Pencil::None
        }
    }

    /// A site row: the address, the function holding it, its line of C.
    fn site_row(
        &self,
        ix: usize,
        row: &SiteRow,
        go: Option<Go>,
        targets: &[Go],
        at: Option<u64>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = self.key.unwrap_or_default();
        let excerpt = match row.function {
            Some(function) => self.code.read(cx).excerpt(key, function, row.site, row.names),
            None => ExcerptState::None,
        };
        let learn = self.learn.read(cx);
        // An agent's rename of what the line refers to shows on the pink
        // tint, as the C view shows it.
        let renamed: Option<(u64, SharedString)> =
            row.names.and_then(|names| learn.renamed(key, &learn::Token::Function(names)).map(|renamed| (names, renamed.new)));
        let marked = move |address: Option<u64>, piece: &str| {
            renamed.as_ref().is_some_and(|(names, new)| address == Some(*names) || (address.is_none() && piece == new.as_ref()))
        };
        let selected = go.as_ref().is_some_and(|go| self.selected(go, targets, at));
        let tip = row.tip.clone();
        rows::row(("binary-ref-site", ix), selected, t)
            .child(rows::site_cell(row.site, t))
            .child(rows::function_cell(row.name.clone(), row.named, self.pencil(row.function, cx), rows::FUNCTION_W, t))
            .child(rows::excerpt_cell(&excerpt, marked, t))
            .when_some(row.tag.clone(), |this, tag| this.child(div().flex_none().pl(px(8.)).child(rows::tag(tag, t))))
            .when_some(tip, |this, tip| this.managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
            .when_some(go, |this, go| {
                this.on_click(cx.listener(move |this, _, window, cx| {
                    this.cursor = None;
                    this.focus.focus(window, cx);
                    this.go(go.clone(), window, cx);
                }))
            })
            .into_any_element()
    }

    /// The line of a list without rows, or the "Show more" row of a list
    /// with more pages.
    fn list_state<R>(listing: &Listing<R>, empty: &str, t: &Tokens) -> Option<Div> {
        if listing.rows.is_empty() {
            return Some(match &listing.fetch {
                Fetch::Failed(message) => rows::quiet(message.clone(), t).text_color(t.error_text),
                Fetch::Idle => rows::quiet("", t),
                Fetch::Done => rows::quiet(empty.to_owned(), t),
                fetch => rows::quiet(fetch.waiting_label().unwrap_or_default(), t),
            });
        }
        None
    }

    fn more(id: &'static str, busy: bool, t: &Tokens) -> Stateful<Div> {
        rows::row(id, false, t).text_size(px(11.5)).text_color(if busy { t.text_muted } else { t.link }).child(if busy {
            "Reading…"
        } else {
            "Show more"
        })
    }

    /// A3: "Called by" with excerpts beside "Calls" with import tags.
    fn render_function(&self, address: u64, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let targets = self.targets(cx);
        let at = self.session.read(cx).active().and_then(|binary| binary.place.as_ref()?.address);
        let count = |listing: &Listing<CallRow>| (!listing.rows.is_empty() || listing.finished()).then(|| listing.count().to_string());
        let callers: Vec<AnyElement> = self
            .callers
            .rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| {
                let site = *row.call_sites.first()?;
                let more = row.call_site_count.saturating_sub(1);
                let title = row.title();
                let tip = (more > 0).then(|| {
                    let listed: Vec<String> = row.call_sites.iter().map(|site| dove_binary::wire::hex(*site)).collect();
                    SharedString::from(format!("{} calls it {} times: at {}", title, row.call_site_count, listed.join(", ")))
                });
                let site_row = SiteRow {
                    site,
                    function: row.address.filter(|_| row.navigable),
                    named: !rows::is_generated(&title),
                    name: title.into(),
                    names: Some(address),
                    tag: None,
                    tip,
                };
                Some(self.site_row(ix, &site_row, caller_go(row), &targets, at, t, cx))
            })
            .collect();
        let callees: Vec<AnyElement> =
            self.callees.rows.iter().enumerate().map(|(ix, row)| self.callee_row(ix, row, &targets, t, cx)).collect();
        let notes: Vec<&str> = [&self.callers.note, &self.callees.note].into_iter().flatten().map(SharedString::as_ref).collect();
        let detail = (!notes.is_empty()).then(|| SharedString::from(notes.join("\n")));
        let callers_more = self.callers.next.is_some();
        let callees_more = self.callees.next.is_some();
        h_flex()
            .size_full()
            .py(px(6.))
            .px(px(8.))
            .items_center()
            .child(
                v_flex()
                    .h_full()
                    .w(relative(478. / 814.))
                    .flex_none()
                    .gap(px(1.))
                    .pr(px(8.))
                    .border_r_1()
                    .border_color(t.veil(0x12))
                    .child(rows::head("Called by", count(&self.callers), t))
                    .child(
                        v_flex()
                            .id("binary-ref-callers")
                            .w_full()
                            .min_h_0()
                            .flex_shrink(1.)
                            .gap(px(1.))
                            .overflow_y_scroll()
                            .children(callers)
                            .children(Self::list_state(&self.callers, "Nothing calls it directly.", t))
                            .when(callers_more, |this| {
                                this.child(Self::more("binary-ref-callers-more", self.callers.fetch.busy(), t).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if let Some(next) = this.callers.next.filter(|_| !this.callers.fetch.busy()) {
                                            this.fetch_calls(CallDirection::Callers, next, cx);
                                        }
                                    },
                                )))
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        rows::hint(
                            "binary-ref-hint",
                            "Sites are read from the file. Which function holds each one is inferred.",
                            detail,
                            t,
                        )
                        .pb(px(2.)),
                    ),
            )
            .child(
                v_flex()
                    .id("binary-ref-callees")
                    .flex_1()
                    .min_w_0()
                    .max_h_full()
                    .gap(px(1.))
                    .pl(px(8.))
                    .overflow_y_scroll()
                    .child(rows::head("Calls", count(&self.callees), t))
                    .children(callees)
                    .children(Self::list_state(&self.callees, "It calls nothing directly.", t))
                    .when(callees_more, |this| {
                        this.child(Self::more("binary-ref-callees-more", self.callees.fetch.busy(), t).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(next) = this.callees.next.filter(|_| !this.callees.fetch.busy()) {
                                    this.fetch_calls(CallDirection::Callees, next, cx);
                                }
                            },
                        )))
                    }),
            )
            .into_any_element()
    }

    /// A row of "Calls": the callee, an import's tag, how many sites.
    fn callee_row(&self, ix: usize, row: &CallRow, targets: &[Go], t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let title = row.title();
        let named = !rows::is_generated(&title);
        let sites = match row.call_site_count.max(1) {
            1 => "1 site".to_owned(),
            n => format!("{n} sites"),
        };
        let mut tip = vec![format!("How: {}", row.via_label())];
        if let Some(library) = &row.library {
            tip.push(format!("Imported from {library}"));
        }
        let tip = SharedString::from(tip.join("\n"));
        let go = callee_go(row);
        let selected = go.as_ref().is_some_and(|go| self.selected(go, targets, None));
        rows::row(("binary-ref-callee", ix), selected, t)
            .gap(px(7.))
            .child(
                Icon::new(if row.import { IconName::Import } else { IconName::SquareFunction })
                    .size(px(13.))
                    .flex_none()
                    .text_color(t.text_muted),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(if named { t.syntax.function } else { t.text_secondary })
                    .child(title),
            )
            .when(row.import, |this| this.child(rows::tag("import", t)))
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(sites))
            .managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .when_some(go, |this, go| {
                this.on_click(cx.listener(move |this, _, window, cx| {
                    this.cursor = None;
                    this.focus.focus(window, cx);
                    this.go(go.clone(), window, cx);
                }))
            })
            .into_any_element()
    }

    /// B1 and an address: who uses it, each use with its line; for a
    /// string, the strings beside it.
    fn render_users(&self, address: u64, title: String, string: bool, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let targets = self.targets(cx);
        let at = self.session.read(cx).active().and_then(|binary| binary.place.as_ref()?.address);
        let count = (!self.users.rows.is_empty() || self.users.finished()).then(|| self.users.count().to_string());
        let users: Vec<AnyElement> = self
            .users
            .rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| {
                let site = row.site?;
                let name = row.function_label().or_else(|| row.section.clone()).unwrap_or_default();
                let site_row = SiteRow {
                    site,
                    function: row.function.filter(|_| row.kind.is_code()),
                    named: row.function.is_some() && !rows::is_generated(&name),
                    name: name.into(),
                    names: Some(address),
                    tag: (row.kind == XrefKind::Pointer).then(|| SharedString::from("pointer")),
                    tip: Some(SharedString::from(row.kind.describe())),
                };
                Some(self.site_row(ix, &site_row, user_go(row), &targets, at, t, cx))
            })
            .collect();
        let near_title = match &self.near.section {
            Some(section) => format!("Strings near it in {section}"),
            None => "Strings near it".to_owned(),
        };
        let near: Vec<AnyElement> = self
            .near
            .rows
            .iter()
            .enumerate()
            .map(|(ix, (near, literal))| {
                let go = Go::String(*near, literal.clone());
                let selected = self.selected(&go, &targets, at);
                rows::row(("binary-ref-near", ix), selected, t)
                    .h(px(22.))
                    .child(rows::site_cell(*near, t))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.syntax.literal)
                            .child(literal.clone()),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.cursor = None;
                        this.go(go.clone(), window, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let more = self.users.next.is_some();
        v_flex()
            .id("binary-ref-users")
            .size_full()
            .py(px(6.))
            .px(px(16.))
            .gap(px(1.))
            .overflow_y_scroll()
            .child(rows::head(title, count, t))
            .children(users)
            .children(Self::list_state(&self.users, "Nothing Dove found refers to it.", t))
            .when(more, |this| {
                this.child(Self::more("binary-ref-users-more", self.users.fetch.busy(), t).on_click(cx.listener(|this, _, _, cx| {
                    if let Some(next) = this.users.next.filter(|_| !this.users.fetch.busy()) {
                        this.fetch_users(next, cx);
                    }
                })))
            })
            .when(string && !self.near.rows.is_empty(), |this| {
                this.child(div().flex_none().h(px(10.))).child(rows::head(near_title, Some(String::new()), t)).children(near)
            })
    }

    /// B5: the calls through a slot.
    fn render_slot(&self, subject: &SlotSubject, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let key = self.key.unwrap_or_default();
        let targets = self.targets(cx);
        let at = self.session.read(cx).active().and_then(|binary| binary.place.as_ref()?.address);
        let sites = self.slot_sites(key, cx);
        let reading = self.slot.searching > 0
            || self
                .slot
                .candidates
                .keys()
                .any(|function| matches!(self.code.read(cx).state(key, *function), Some(CodeState::Queued | CodeState::Loading)));
        let n = subject.index;
        let rows: Vec<AnyElement> = sites
            .iter()
            .enumerate()
            .map(|(ix, (function, name, site))| {
                let label = name.clone().unwrap_or_else(|| format!("sub_{function:x}").into());
                let site_row = SiteRow {
                    site: site.site,
                    function: Some(*function),
                    named: !rows::is_generated(&label),
                    name: label.clone(),
                    names: None,
                    tag: (site.tie == Tie::Unknown).then(|| SharedString::from("class not known")),
                    tip: Some(match (&site.class, site.tie) {
                        (Some(class), _) => format!("The object is a {class}: the call loads slot {n} of its table (inferred).").into(),
                        _ => format!("A call through slot {n}; the object's class is not known here (inferred).").into(),
                    }),
                };
                let go = Go::Place(Place { function: Some(*function), address: Some(site.site), name: Some(label) });
                self.site_row(ix, &site_row, Some(go), &targets, at, t, cx)
            })
            .collect();
        let tied = sites.iter().filter(|(_, _, site)| site.tie == Tie::Table).count();
        let unknown = sites.len() - tied;
        let these = match (tied, unknown) {
            (1, 0) => "This site loads from this table.".to_owned(),
            (tied, 0) => format!("These {tied} sites load from this table."),
            (0, _) => "At these sites the object's class is not known.".to_owned(),
            (tied, _) => format!("{tied} of these sites load from this table; at the others the object's class is not known."),
        };
        let hint = format!("A call through slot {n} can reach any class that overrides it. {these}");
        let empty = if reading { "Reading…" } else { "Dove found no call through this slot." };
        v_flex()
            .id("binary-ref-slot")
            .size_full()
            .py(px(6.))
            .px(px(16.))
            .gap(px(1.))
            .overflow_y_scroll()
            .child(rows::head(format!("Calls through slot {n}"), Some(sites.len().to_string()), t))
            .children(rows)
            .when(sites.is_empty(), |this| {
                this.child(match &self.slot.failed {
                    Some(message) if !reading => rows::quiet(message.clone(), t).text_color(t.error_text),
                    _ => rows::quiet(empty, t),
                })
            })
            .when(!sites.is_empty(), |this| this.child(rows::hint("binary-ref-slot-hint", hint, None, t).pt(px(8.))))
    }
}

/// The design's order of "Calls": imports first, then the file's own
/// functions, each group in the order the function first calls them.
fn order_callees(rows: &mut [CallRow]) {
    rows.sort_by_key(|row| (!row.import, row.call_sites.iter().min().copied().unwrap_or(u64::MAX)));
}

/// Where a caller row goes: the call site in the caller.
fn caller_go(row: &CallRow) -> Option<Go> {
    let site = *row.call_sites.first()?;
    let function = row.address.filter(|_| row.navigable);
    Some(Go::Place(Place { function, address: Some(site), name: Some(row.title().into()) }))
}

/// Where a callee row goes: the callee, or for an import (code in another
/// file) its call in the shown function.
fn callee_go(row: &CallRow) -> Option<Go> {
    match row.address.filter(|_| row.navigable) {
        Some(function) => Some(Go::Place(Place { function: Some(function), address: Some(function), name: Some(row.title().into()) })),
        None => row.call_sites.first().map(|site| Go::Select(*site)),
    }
}

/// Where a reference row goes: the site in its function.
fn user_go(row: &XrefRow) -> Option<Go> {
    let site = row.site?;
    Some(Go::Place(Place { function: row.function, address: Some(site), name: row.function_label().map(Into::into) }))
}

/// A string as code writes it: `L"…"` for UTF-16, `"…"` otherwise.
fn literal(encoding: &str, text: &str) -> String {
    let prefix = if encoding.starts_with("utf16") { "L" } else { "" };
    format!("{prefix}\"{text}\"")
}

impl Focusable for ReferencesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ReferencesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if let Some(state) = super::binary_state("binary-references-state", &self.session, &t, cx) {
            return state.into_any_element();
        }
        // An app's method (D1): who sends what it handles, and the
        // manifest's word on it, from the package's own reading.
        // From the session's stop: this renders inside the dock, which
        // can't be read while it draws.
        let method = self
            .session
            .read(cx)
            .current()
            .and_then(|(key, stop)| super::document::DocumentId::of_stop(key, &stop))
            .filter(|id| id.kind == super::package::method::KIND.name);
        if let Some(id) = method {
            return super::package::references::view(&self.session, &id, cx).into_any_element();
        }
        let body = match self.subject.clone() {
            Some(Subject::Function { address, .. }) => self.render_function(address, &t, cx),
            Some(Subject::Address { address, name }) => {
                let name = name.map(String::from).unwrap_or_else(|| dove_binary::wire::hex(address));
                self.render_users(address, format!("Used by {name}"), false, &t, cx).into_any_element()
            }
            Some(Subject::String { address, text }) => {
                self.render_users(address, format!("Used by  {text}"), true, &t, cx).into_any_element()
            }
            Some(Subject::Slot(slot)) => self.render_slot(&slot, &t, cx).into_any_element(),
            None => {
                return super::empty_state(
                    "binary-references-state",
                    IconName::Network,
                    "Nothing to look up".into(),
                    "Go to a function to see who calls it and what it calls.".into(),
                    &t,
                )
                .into_any_element();
            }
        };
        div()
            .id("binary-references")
            .key_context("BinaryReferences")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn calls_list_imports_first_each_by_first_site() {
        let row = |name: &str, import: bool, site: u64| CallRow {
            name: Some(name.into()),
            import,
            call_sites: vec![site],
            call_site_count: 1,
            ..CallRow::default()
        };
        let mut rows =
            vec![row("own_b", false, 0x30), row("ReadFile", true, 0x40), row("own_a", false, 0x10), row("CreateFileW", true, 0x20)];
        order_callees(&mut rows);
        let names: Vec<String> = rows.iter().map(CallRow::title).collect();
        assert_eq!(names, ["CreateFileW", "ReadFile", "own_a", "own_b"]);
    }

    #[test]
    fn strings_are_written_as_code_writes_them() {
        assert_eq!(literal("utf16le", "UTF-8 with BOM"), "L\"UTF-8 with BOM\"");
        assert_eq!(literal("ascii", "bad allocation"), "\"bad allocation\"");
    }

    #[test]
    fn a_caller_goes_to_its_call_and_an_import_callee_to_the_call_here() {
        let caller = CallRow { address: Some(0x1000), call_sites: vec![0x1010], call_site_count: 1, navigable: true, ..CallRow::default() };
        assert_eq!(
            caller_go(&caller),
            Some(Go::Place(Place { function: Some(0x1000), address: Some(0x1010), name: Some("sub_1000".into()) }))
        );
        let import = CallRow {
            address: Some(0x9000),
            name: Some("CreateFileW".into()),
            call_sites: vec![0x2020],
            import: true,
            navigable: false,
            ..CallRow::default()
        };
        assert_eq!(callee_go(&import), Some(Go::Select(0x2020)));
    }
}
