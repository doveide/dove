//! A kernelcache document (frame D2): an iPhone update's kernel as its
//! kexts, its BSD system call table, its Mach trap table and its MIG
//! subsystems (`kernelcache`). A handler opens as the kernel's function;
//! selecting a row decompiles it to say how long it is.

use std::rc::Rc;

use dove_binary::wire::{
    self,
    kernel::{self, Entry, Facts, Kext, Page as TablePage, Source, Subsystem, View},
    units::size_label,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Kind, PageKey, contents::call, parts};
use crate::{
    binary::session::{BinaryKey, BinarySession, NoteLevel, Page, Shown, Stop, Target},
    pages::binary::document::{Crumb, Document, DocumentId, DocumentView, Kind as DocumentKind},
    theme::{Tokens, tokens, with_alpha},
};

pub const KIND: DocumentKind = DocumentKind { name: Kind::Kernel.name(), open };

/// Table rows shown before "N more".
const FIRST_ROWS: usize = 11;

fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let PageKey::Kernelcache { member } = PageKey::decode(&id.key)? else {
        return None;
    };
    let doc = cx.new(|cx| KernelDocument::new(session.clone(), id.binary, member, window, cx));
    Some(Rc::new(doc))
}

/// One view's rows as read.
enum Table {
    Kexts(TablePage<Kext>),
    Entries(TablePage<Entry>, Option<usize>),
    Mig(TablePage<Subsystem>),
}

pub struct KernelDocument {
    session: Entity<BinarySession>,
    /// The IPSW.
    key: BinaryKey,
    member: usize,
    name: SharedString,
    view: View,
    source: Option<Source>,
    facts: Option<Facts>,
    table: Option<Result<Table, SharedString>>,
    filter: Entity<InputState>,
    /// The selected row's number (syscall, trap) or index.
    selected: Option<u32>,
    /// Lines of the selected handler's C, once decompiled.
    decompiled: Option<(u32, usize)>,
    all_rows: bool,
    /// The kernel read as a binary of its own, for its functions.
    kernel: Option<BinaryKey>,
    focus_handle: FocusHandle,
    fetch: Option<Task<()>>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl KernelDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, member: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let subscriptions = vec![cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.all_rows = false;
                this.load(cx);
            }
        })];
        let name = super::contents_if_open(&session, key, cx)
            .and_then(|contents| contents.read(cx).members().iter().find(|m| m.index == member).map(|m| m.file_name().to_owned()))
            .unwrap_or_else(|| "kernelcache".to_owned());
        let mut this = Self {
            session,
            key,
            member,
            name: name.into(),
            view: View::Syscalls,
            source: None,
            facts: None,
            table: None,
            filter,
            selected: None,
            decompiled: None,
            all_rows: false,
            kernel: None,
            focus_handle: cx.focus_handle(),
            fetch: None,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.resolve(cx);
        this
    }

    fn client(&self, cx: &App) -> Option<dove_binary::Client> {
        self.session.read(cx).get(self.key)?.client.clone()
    }

    /// The kernelcache member as a stored binary, then the first view.
    fn resolve(&mut self, cx: &mut Context<Self>) {
        let Some(contents) = super::contents(&self.session, self.key, cx) else {
            self.table = Some(Err("The update's contents are not read yet.".into()));
            return;
        };
        let member = contents.update(cx, |contents, cx| contents.member_id(self.member, cx));
        self.tasks.push(cx.spawn(async move |this, cx| {
            let member = member.await;
            let _ = this.update(cx, |this, cx| match member {
                Ok(member) => {
                    this.source = Some(Source::Id(member.binary_id));
                    this.load(cx);
                }
                Err(message) => {
                    this.table = Some(Err(message.into()));
                    cx.notify();
                }
            });
        }));
    }

    fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            self.selected = None;
            self.decompiled = None;
            self.all_rows = false;
            self.load(cx);
        }
    }

    /// Read the view's rows (every page; the tables are hundreds long).
    fn load(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(source)) = (self.client(cx), self.source.clone()) else {
            return;
        };
        let view = self.view;
        let query = self.filter.read(cx).value().to_string();
        self.table = None;
        cx.notify();
        self.fetch = Some(cx.spawn(async move |this, cx| {
            let read = async {
                let mut offset = Some(0);
                let mut table: Option<Table> = None;
                let mut facts = Facts::default();
                while let Some(at) = offset {
                    let reply = call(&client, "kernelcache", kernel::arguments(&source, view, at, Some(&query))).await?;
                    let next = match (view, &mut table) {
                        (View::Kexts, slot) => {
                            let page = kernel::parse_kexts(&reply)?;
                            facts = page.facts.clone();
                            let next = page.next_offset;
                            match slot {
                                Some(Table::Kexts(all)) => all.rows.extend(page.rows),
                                _ => *slot = Some(Table::Kexts(page)),
                            }
                            next
                        }
                        (View::Mig, slot) => {
                            let page = kernel::parse_mig(&reply)?;
                            facts = page.facts.clone();
                            let next = page.next_offset;
                            match slot {
                                Some(Table::Mig(all)) => all.rows.extend(page.rows),
                                _ => *slot = Some(Table::Mig(page)),
                            }
                            next
                        }
                        (_, slot) => {
                            let count = kernel::table_count(&reply);
                            let page = kernel::parse_entries(&reply)?;
                            facts = page.facts.clone();
                            let next = page.next_offset;
                            match slot {
                                Some(Table::Entries(all, _)) => all.rows.extend(page.rows),
                                _ => *slot = Some(Table::Entries(page, count)),
                            }
                            next
                        }
                    };
                    offset = next.filter(|next| *next > at);
                }
                Ok::<_, String>((table, facts))
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                match read {
                    Ok((table, facts)) => {
                        this.facts = Some(facts);
                        this.table = table.map(Ok);
                    }
                    Err(message) => this.table = Some(Err(message.into())),
                }
                cx.notify();
            });
        }));
    }

    /// The kernel itself as a binary (`kernelcache_select_kext`), for its
    /// functions; then `then` with its key.
    fn with_kernel(
        &mut self,
        then: impl FnOnce(&mut BinarySession, BinaryKey, &mut Context<BinarySession>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if let Some(kernel) = self.kernel {
            self.session.update(cx, |session, cx| then(session, kernel, cx));
            return;
        }
        let (Some(client), Some(source)) = (self.client(cx), self.source.clone()) else {
            return;
        };
        let session = self.session.clone();
        let key = self.key;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let selected = async {
                kernel::parse_selected(
                    &call(&client, "kernelcache_select_kext", kernel::select_arguments(&source, "com.apple.kernel")).await?,
                )
            }
            .await;
            match selected {
                Ok(id) => {
                    let opened = session.update(cx, |session, cx| {
                        let current = session.active_key();
                        let kernel = session.open_member(key, id, "com.apple.kernel", cx);
                        // Reading it is no reason to leave this document.
                        if let Some(current) = current {
                            session.activate(current, cx);
                        }
                        kernel
                    });
                    if let Some(kernel) = opened {
                        let _ = this.update(cx, |this, cx| {
                            this.kernel = Some(kernel);
                            this.session.update(cx, |session, cx| then(session, kernel, cx));
                        });
                    }
                }
                Err(message) => {
                    session.update(cx, |session, cx| session.note(Some(key), NoteLevel::Error, message, cx));
                }
            }
        }));
    }

    /// Select a table row and say how long its handler's C is.
    fn select(&mut self, number: u32, handler: u64, cx: &mut Context<Self>) {
        self.selected = Some(number);
        self.decompiled = None;
        cx.notify();
        let weak = cx.weak_entity();
        self.with_kernel(
            move |session, kernel, cx| {
                // The kernel may still be opening (the first row picked).
                let ready = session.when_ready(kernel);
                cx.spawn(async move |session, cx| {
                    if ready.await.is_err() {
                        return;
                    }
                    let Ok(Some((client, id))) = session.update(cx, |session, _| {
                        session.get(kernel).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
                    }) else {
                        return;
                    };
                    let arguments =
                        serde_json::json!({"binary_id": id, "address": wire::hex(handler), "max_bytes": 1024, "budget_ms": 15_000});
                    // A kernel's function index takes a while the first
                    // time: asked again while the engine prepares it, as
                    // long as the row stays selected.
                    let lines = loop {
                        match wire::settle::settle(client.call("decompile", arguments.clone()).await) {
                            wire::settle::Settled::Answer(reply) => break wire::decompile::Decompilation::parse(&reply).total_lines,
                            wire::settle::Settled::Again { after_ms, .. } => {
                                cx.background_executor().timer(std::time::Duration::from_millis(after_ms)).await;
                                if !weak.read_with(cx, |this, _| this.selected == Some(number)).unwrap_or(false) {
                                    return;
                                }
                            }
                            wire::settle::Settled::Failed(_) | wire::settle::Settled::TooLarge(_) => return,
                        }
                    };
                    if let Some(lines) = lines {
                        let _ = weak.update(cx, |this, cx| {
                            if this.selected == Some(number) {
                                this.decompiled = Some((number, lines));
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            },
            cx,
        );
    }

    /// Open a handler as the kernel's function.
    fn open_handler(&mut self, handler: u64, cx: &mut Context<Self>) {
        self.with_kernel(
            move |session, kernel, cx| {
                session.show(kernel, Target { function: None, address: Some(handler) }, cx).detach();
            },
            cx,
        );
    }

    fn render_header(&self, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let facts = self.facts.as_ref();
        let mut words = Vec::new();
        if let Some(facts) = facts.filter(|facts| !facts.architecture.is_empty()) {
            words.push(facts.architecture.clone());
        }
        words.extend(facts.and_then(|facts| facts.unpacked_size).map(size_label));
        let views = [
            (View::Kexts, IconName::Boxes, 10.8, "Kexts"),
            (View::Syscalls, IconName::ListTree, 9.75, "Syscalls"),
            (View::MachTraps, IconName::ListTree, 9.75, "Mach traps"),
            (View::Mig, IconName::Network, 10.8, "MIG"),
        ];
        let switch = views.into_iter().map(|(view, icon, size, label)| {
            parts::segment(("binary-kernel-view", view as usize), icon, size, label, self.view == view, t)
                .on_click(cx.listener(move |this, _, _, cx| this.set_view(view, cx)))
        });
        parts::header("binary-kernel-header", t)
            .child(parts::title("com.apple.kernel", t))
            .when(facts.is_some_and(|facts| facts.codec.is_some()), |row| row.child(parts::chip("Unpacked", t.green)))
            .when(!words.is_empty(), |row| row.child(parts::facts(words.join(" · "), t)))
            .child(div().flex_1())
            .child(parts::switch(t).children(switch))
    }

    fn render_table(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let table = match &self.table {
            None => return parts::message("binary-kernel-table", "Reading the kernelcache…", t).into_any_element(),
            Some(Err(message)) => return parts::message("binary-kernel-table", message.clone(), t).into_any_element(),
            Some(Ok(table)) => table,
        };
        let filter = Input::new(&self.filter).appearance(false).cleanable(false).px_0().py_0().text_size(px(12.)).text_color(t.text);
        let field = h_flex()
            .flex_1()
            .max_w(px(225.))
            .h(px(26.))
            .gap(px(7.))
            .pl(px(8.))
            .pr(px(6.))
            .rounded(px(6.))
            .bg(with_alpha(gpui_kit::black(), 0x38))
            .border_1()
            .border_color(t.veil(0x12))
            .child(Icon::new(IconName::Search).size(px(9.1)).text_color(t.text_faint))
            .child(div().flex_1().child(filter));
        let (title, subtitle, head, rows, total): (String, Option<String>, [&str; 5], Vec<AnyElement>, usize) = match table {
            Table::Entries(page, count) => {
                let noun = if self.view == View::Syscalls { "system calls" } else { "Mach traps" };
                let count = count.unwrap_or(page.total);
                let visible: Vec<&Entry> =
                    page.rows.iter().filter(|entry| entry.name.is_some() && (!entry.reserved || entry.number == 0)).collect();
                let rows = visible.iter().map(|entry| self.render_entry(entry, t, cx)).collect();
                (
                    format!("{} {noun}", wire::container::count_label(count)),
                    page.table.map(|table| format!("read from the table at {}", kernel::address_label(table))),
                    ["#", "NAME", "NAME IS", "HANDLER", ""],
                    rows,
                    count,
                )
            }
            Table::Kexts(page) => {
                let rows = page.rows.iter().enumerate().map(|(ix, kext)| self.render_kext(ix, kext, t)).collect();
                (
                    format!("{} images", wire::container::count_label(page.total)),
                    Some("the kernel and its kexts, in load order".to_owned()),
                    ["#", "BUNDLE", "VERSION", "LOAD ADDRESS", "CODE"],
                    rows,
                    page.total,
                )
            }
            Table::Mig(page) => {
                let rows = page.rows.iter().map(|subsystem| self.render_subsystem(subsystem, t)).collect();
                (
                    format!("{} MIG subsystems", wire::container::count_label(page.total)),
                    None,
                    ["IDS", "NAME", "ROUTINES", "SUBSYSTEM", "IMAGE"],
                    rows,
                    page.total,
                )
            }
        };
        let shown = if self.all_rows { rows.len() } else { rows.len().min(FIRST_ROWS) };
        let more = total.saturating_sub(shown);
        let mut rows = rows;
        rows.truncate(shown);
        let names_inferred = matches!(table, Table::Entries(..));
        v_flex()
            .id("binary-kernel-table")
            .size_full()
            .overflow_y_scroll()
            .gap(px(4.))
            .py(px(12.))
            .px(px(20.))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .pb(px(6.))
                    .child(div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                    .children(subtitle.map(|subtitle| div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(subtitle)))
                    .child(div().flex_1())
                    .child(field),
            )
            .child(head_row(head, t))
            .children(rows)
            .when(more > 0 && !self.all_rows, |list| {
                list.child(
                    div()
                        .id("binary-kernel-more")
                        .flex_none()
                        .pt(px(4.))
                        .px(px(6.))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(format!("{} more", wire::container::count_label(more)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.all_rows = true;
                            cx.notify();
                        })),
                )
            })
            .when(names_inferred, |list| {
                list.child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .pt(px(10.))
                        .px(px(6.))
                        .child(Icon::new(IconName::Info).size(px(10.)).text_color(t.text_faint))
                        .child(
                            div().flex_1().min_w_0().whitespace_normal().text_size(px(11.5)).line_height(px(17.)).text_color(t.text_faint).child(
                                "Kernelcaches ship without names. These come from where each entry sits in the table, so they are inferred; the handler addresses are read from the file.",
                            ),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_entry(&self, entry: &Entry, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let (number, handler) = (entry.number, entry.handler);
        let selected = self.selected == Some(number);
        let note = self.decompiled.filter(|(at, _)| *at == number).map(|(_, lines)| format!("decompiled · {lines} lines"));
        let name = entry.name.clone().unwrap_or_else(|| "—".to_owned());
        row(("binary-kernel-entry", number as usize), selected, t)
            .on_click(cx.listener(move |this, _, _, cx| this.select(number, handler, cx)))
            .child(cell_number(number.to_string(), t))
            .child(cell(150.).child(div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.syntax.function).child(name)))
            .child(cell(110.).child(parts::chip(entry.confidence.clone(), t.text_secondary)))
            .child(
                cell(170.).child(
                    div()
                        .id(("binary-kernel-handler", number as usize))
                        .cursor_pointer()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .child(kernel::address_label(handler))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_handler(handler, cx);
                        })),
                ),
            )
            .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).children(note))
            .into_any_element()
    }

    fn render_kext(&self, ix: usize, kext: &Kext, t: &Tokens) -> AnyElement {
        row(("binary-kernel-kext", ix), false, t)
            .child(cell_number(ix.to_string(), t))
            .child(
                cell(150.).min_w(px(150.)).flex_1().child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .text_color(t.syntax.function)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(kext.bundle_id.clone()),
                ),
            )
            .child(cell(110.).child(div().text_size(px(11.5)).text_color(t.text_secondary).child(kext.version.clone().unwrap_or_default())))
            .child(
                cell(170.).child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .child(kext.load_address.map(kernel::address_label).unwrap_or_default()),
                ),
            )
            .child(div().w(px(80.)).text_size(px(11.5)).text_color(t.text_muted).child(size_label(kext.code_bytes)))
            .into_any_element()
    }

    fn render_subsystem(&self, subsystem: &Subsystem, t: &Tokens) -> AnyElement {
        row(("binary-kernel-mig", subsystem.start as usize), false, t)
            .child(cell_number(format!("{}–{}", subsystem.start, subsystem.end), t).w(px(80.)))
            .child(
                cell(150.).child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .text_color(t.syntax.function)
                        .child(subsystem.name.clone().unwrap_or_else(|| "—".to_owned())),
                ),
            )
            .child(cell(110.).child(div().text_size(px(11.5)).text_color(t.text_secondary).child(subsystem.routines.to_string())))
            .child(
                cell(170.).child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .child(kernel::address_label(subsystem.address)),
                ),
            )
            .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).child(subsystem.image.clone()))
            .into_any_element()
    }
}

/// A table row: 26 high, 6 across, cells 8 apart, the selected one tinted.
fn row(id: impl Into<ElementId>, selected: bool, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .w_full()
        .h(px(26.))
        .gap(px(8.))
        .px(px(6.))
        .rounded(px(5.))
        .cursor_pointer()
        .when(selected, |row| row.bg(with_alpha(t.blue, 0x1f)))
        .when(!selected, |row| row.hover(|row| row.bg(t.veil(0x0a))))
}

fn cell(width: f32) -> Div {
    h_flex().flex_none().w(px(width)).gap(px(6.))
}

/// The # column: 40 wide, right-aligned.
fn cell_number(text: String, t: &Tokens) -> Div {
    h_flex().flex_none().w(px(40.)).justify_end().text_size(px(11.5)).text_color(t.text_muted).child(text)
}

fn head_row(head: [&'static str; 5], t: &Tokens) -> Div {
    let label = |text: &'static str| div().text_size(px(10.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint).child(text);
    h_flex()
        .flex_none()
        .w_full()
        .h(px(20.))
        .gap(px(8.))
        .px(px(6.))
        .child(h_flex().flex_none().w(px(40.)).justify_end().child(label(head[0])))
        .child(cell(150.).child(label(head[1])))
        .child(cell(110.).child(label(head[2])))
        .child(cell(170.).child(label(head[3])))
        .child(div().flex_1().child(label(head[4])))
}

impl Focusable for KernelDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for KernelDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: KIND.name, key: PageKey::Kernelcache { member: self.member }.encode().into() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::Box
    }

    fn title(&self, _: &App) -> SharedString {
        "com.apple.kernel".into()
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text(self.name.clone()), Crumb::text("com.apple.kernel")]
    }

    /// The table fills its group: no bottom panel (frame D2).
    fn bottomless(&self, _: &App) -> bool {
        true
    }

    /// The kernel and the selected entry's name (D2's "open").
    fn chip(&self, _: &App) -> (SharedString, SharedString) {
        let entry = match (&self.table, self.selected) {
            (Some(Ok(Table::Entries(page, _))), Some(number)) => {
                page.rows.iter().find(|entry| entry.number == number).and_then(|entry| entry.name.clone())
            }
            _ => None,
        };
        ("com.apple.kernel".into(), entry.map(SharedString::from).unwrap_or_default())
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page { kind: KIND.name, key: PageKey::Kernelcache { member: self.member }.encode().into() })
    }

    fn shown(&self, _: &App) -> Shown {
        let view = match self.view {
            View::Summary => "Summary",
            View::Kexts => "Kexts",
            View::Syscalls => "Syscalls",
            View::MachTraps => "Mach traps",
            View::Mig => "MIG",
        };
        let mut status: Vec<SharedString> = Vec::new();
        if let Some(facts) = &self.facts {
            status.push(format!("kernelcache · {}", facts.architecture).into());
            status.push(facts.layout_label().into());
            // The instruction set, as Apple's kernels name it (frame D2).
            status.push(match facts.architecture.starts_with("arm64") {
                true => "AArch64".into(),
                false => crate::binary::session::architecture_label(&facts.architecture).into(),
            });
        }
        status.push(view.into());
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: "com.apple.kernel".into(),
            mode: Some(view),
            status,
            whole: true,
            ..Shown::default()
        }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        Some(self.render_header(&t, cx).into_any_element())
    }
}

impl Render for KernelDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div().id("binary-kernel").track_focus(&self.focus_handle).size_full().child(self.render_table(&t, cx))
    }
}
