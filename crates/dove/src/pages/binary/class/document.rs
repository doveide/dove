//! The Class document (frame B5): the bar ("wil::ResultException · class ·
//! type information at … · 1 base · 2 virtual functions"), the chain of
//! classes it inherits, a card per virtual table (each slot: its index, the
//! function's address and name, and what it is against the base's table),
//! and "Made at": the functions that build objects of it.
//!
//! A slot row selects the slot (the bottom panel's References lists the
//! calls through it); its address opens the function.

use std::collections::HashMap;

use dove_binary::{
    Client,
    wire::{
        BinaryRef,
        class::{self, Class, ClassReply, VTable},
        instructions::{FunctionAt, FunctionExtent},
        overview::{self, Segment, Summary},
        text,
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{KIND, model, page};
use crate::{
    binary::session::{BinaryKey, BinarySession, Place, SessionEvent, Shown, Stop},
    pages::binary::{
        code::fetch,
        document::{Crumb, Document, DocumentId},
        references,
    },
    theme::{Tokens, tokens, with_alpha},
};

/// A slot of one of the class's tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotRef {
    pub binary: BinaryKey,
    pub class: SharedString,
    /// The table's address point.
    pub vtable: u64,
    pub index: usize,
    /// Bytes from the address point: what a call through it adds to the
    /// table pointer.
    pub offset: u64,
    /// The function in it.
    pub target: Option<u64>,
}

/// What the document read.
struct Read {
    class: Class,
    /// The primary base's record, for its table.
    base: Option<Class>,
    segments: Vec<Segment>,
    names: HashMap<u64, String>,
}

enum State {
    Loading,
    Ready(Box<Read>),
    /// No such class (the engine's word), or the call failed.
    Failed(SharedString),
}

pub struct ClassDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    name: SharedString,
    state: State,
    /// The selected slot: (table, slot) indices.
    selected: Option<(usize, usize)>,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
    _task: Option<Task<()>>,
    _subscription: Subscription,
}

impl ClassDocument {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, name: SharedString, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| {
            if matches!(*event, SessionEvent::Ready(at) if at == key) {
                this.load(cx);
            }
        });
        let mut this = Self {
            session,
            key,
            name,
            state: State::Loading,
            selected: None,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _task: None,
            _subscription: subscription,
        };
        this.load(cx);
        this
    }

    /// The class as read, once it is.
    pub fn class(&self) -> Option<&Class> {
        match &self.state {
            State::Ready(read) => Some(&read.class),
            _ => None,
        }
    }

    /// The selected slot.
    pub fn selected_slot(&self) -> Option<SlotRef> {
        let (table, slot) = self.selected?;
        let class = self.class()?;
        let table = class.vtables.get(table)?;
        let slot = table.slots.get(slot)?;
        Some(SlotRef {
            binary: self.key,
            class: self.name.clone(),
            vtable: table.address,
            index: slot.index,
            offset: slot.offset,
            target: slot.target,
        })
    }

    /// Select a slot: References lists the calls through it.
    fn select(&mut self, table: usize, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some((table, slot));
        if let Some(slot) = self.selected_slot() {
            let session = self.session.clone();
            let subject = references::SlotSubject { class: slot.class, index: slot.index as u32, offset: slot.offset, target: slot.target };
            cx.defer_in(window, move |_, window, cx| references::show_slot(&session, slot.binary, subject, window, cx));
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some((client, id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let name = self.name.to_string();
        self._task = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let read = read(&client, &id, &name, &executor).await;
            let _ = this.update(cx, |this, cx| {
                this.state = match read {
                    Ok(read) => State::Ready(Box::new(read)),
                    Err(message) => State::Failed(message),
                };
                cx.notify();
            });
        }));
    }

    fn go(&mut self, address: u64, name: Option<String>, cx: &mut Context<Self>) {
        let place = Place { function: Some(address), address: Some(address), name: name.map(SharedString::from) };
        self.session.update(cx, |session, cx| session.navigate(self.key, place, cx));
    }

    fn render_bar(&self, t: &Tokens) -> Div {
        let detail = self.class().map(model::header_detail);
        h_flex()
            .flex_none()
            .w_full()
            .h(px(40.))
            .gap(px(9.))
            .pl(px(16.))
            .pr(px(12.))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(text::label(&self.name)),
            )
            .children(detail.map(|detail| div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail)))
    }

    fn render_inherits(&self, class: &Class, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let chain = model::inherit_chain(class);
        if chain.len() < 2 {
            return None;
        }
        let last = chain.len() - 1;
        let mut row = h_flex().gap(px(6.));
        for (ix, name) in chain.into_iter().enumerate() {
            if ix > 0 {
                row = row.child(Icon::new(IconName::ChevronRight).size(px(10.)).text_color(t.text_faint));
            }
            let me = ix == last;
            let target = name.clone();
            row = row.child(
                div()
                    .id(("binary-class-base", ix))
                    .flex_none()
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .border_1()
                    .when(me, |chip| chip.bg(with_alpha(t.blue, 0x24)).border_color(with_alpha(t.blue, 0x80)))
                    .when(!me, |chip| {
                        chip.border_color(t.veil(0x1f)).cursor_pointer().hover(|chip| chip.bg(t.veil(0x0d))).on_click(cx.listener(
                            move |this, _, _, cx| {
                                super::show(&this.session, this.key, &target, cx);
                            },
                        ))
                    })
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(t.text)
                    .child(text::label(&name)),
            );
        }
        Some(
            h_flex().w_full().gap(px(8.)).child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child("Inherits")).child(row),
        )
    }

    fn card(head: Div, t: &Tokens) -> Div {
        v_flex()
            .w_full()
            .gap(px(8.))
            .pt(px(12.))
            .px(px(14.))
            .pb(px(14.))
            .rounded(px(10.))
            .bg(t.veil(0x08))
            .border_1()
            .border_color(t.veil(0x14))
            .child(head)
    }

    fn caps(label: &'static str, t: &Tokens) -> Div {
        div().text_size(px(10.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint).child(label)
    }

    fn link(&self, id: impl Into<ElementId>, address: u64, name: Option<String>, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .cursor_pointer()
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .text_color(t.blue)
            .hover(|link| link.underline())
            .child(format!("0x{address:x}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.go(address, name.clone(), cx);
            }))
    }

    fn render_table(&self, ix: usize, table: &VTable, read: &Read, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let class = &read.class;
        let section = section_of(&read.segments, table.address);
        let place = match section {
            Some(section) => format!("0x{:x} in {section}", table.address),
            None => format!("0x{:x}", table.address),
        };
        let title = if table.offset == 0 { "Virtual table".to_owned() } else { format!("Virtual table at +0x{:x}", table.offset) };
        let head = h_flex()
            .w_full()
            .gap(px(7.))
            .child(Icon::new(IconName::ListTree).size(px(14.)).text_color(t.text_muted))
            .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
            .child(div().flex_1())
            .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(place));
        let thead = h_flex()
            .w_full()
            .h(px(20.))
            .px(px(6.))
            .gap(px(8.))
            .child(div().flex_none().w(px(40.)).child(Self::caps("SLOT", t)))
            .child(div().flex_none().w(px(96.)).child(Self::caps("ADDRESS", t)))
            .child(div().flex_none().w(px(170.)).child(Self::caps("FUNCTION", t)))
            .child(div().flex_1());
        let base = model::primary_base(class).zip(read.base.as_ref().and_then(|base| base.vtables.first()));
        let rows: Vec<Stateful<Div>> = table
            .slots
            .iter()
            .enumerate()
            .map(|(slot_ix, slot)| {
                let name = slot.target.map(|target| {
                    read.names
                        .get(&target)
                        .cloned()
                        .unwrap_or_else(|| if slot.named_by_symbol { slot.name.clone() } else { model::function_label(None, target) })
                });
                let note = model::slot_note(class, table, slot, base);
                let selected = self.selected == Some((ix, slot_ix));
                h_flex()
                    .id(("binary-class-slot", ix * 100_000 + slot_ix))
                    .w_full()
                    .h(px(24.))
                    .px(px(6.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(with_alpha(t.blue, 0x1f)))
                    .when(!selected, |row| row.hover(|row| row.bg(t.veil(0x08))))
                    .child(div().flex_none().w(px(40.)).text_size(px(11.5)).text_color(t.text_muted).child(slot.index.to_string()))
                    .child(div().flex_none().w(px(96.)).children(
                        slot.target.map(|target| self.link(("binary-class-slot-go", ix * 100_000 + slot_ix), target, name.clone(), t, cx)),
                    ))
                    .child(
                        div()
                            .flex_none()
                            .w(px(170.))
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .children(name.clone()),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(note))
                    .on_click(cx.listener(move |this, _, window, cx| this.select(ix, slot_ix, window, cx)))
            })
            .collect();
        let more = table.slot_count.saturating_sub(table.slots.len());
        Self::card(head, t).child(thead).children(rows).when(more > 0, |card| {
            card.child(div().px(px(6.)).text_size(px(11.5)).text_color(t.text_muted).child(format!("{more} more slots could not be read.")))
        })
    }

    fn render_made_at(&self, read: &Read, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let (made, inferred) = model::made_at(&read.class);
        if made.is_empty() {
            return None;
        }
        let head = h_flex()
            .w_full()
            .gap(px(7.))
            .child(Icon::new(IconName::Pin).size(px(14.)).text_color(t.text_muted))
            .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Made at"))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(made.len().to_string()));
        let rows: Vec<Div> = made
            .iter()
            .enumerate()
            .map(|(ix, &address)| {
                let name = read.names.get(&address).cloned();
                let member = read.class.constructors.iter().find(|member| member.address == address);
                let note = member.and_then(|member| member.name.clone().filter(|symbol| Some(symbol) != name.as_ref())).unwrap_or_default();
                h_flex()
                    .w_full()
                    .h(px(24.))
                    .px(px(6.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .child(div().flex_none().w(px(96.)).child(self.link(("binary-class-made", ix), address, name.clone(), t, cx)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(150.))
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(model::function_label(name.as_deref(), address)),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(note))
            })
            .collect();
        Some(
            Self::card(head, t)
                .child(
                    div()
                        .w_full()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(t.text_secondary)
                        .child(model::made_at_text(made.len(), inferred)),
                )
                .children(rows),
        )
    }
}

/// The section `address` lies in.
fn section_of(segments: &[Segment], address: u64) -> Option<String> {
    segments
        .iter()
        .find(|segment| segment.address.is_some_and(|start| (start..start + segment.memory_size.max(segment.file_size)).contains(&address)))
        .map(|segment| text::label(&segment.name))
}

/// Read class `name`: every slot of its tables, its primary base's record,
/// the binary's sections and the names of the functions it points to.
async fn read(client: &Client, id: &str, name: &str, executor: &BackgroundExecutor) -> Result<Read, SharedString> {
    let read_class = async |class: &str, offset: usize| -> Result<ClassReply, SharedString> {
        let reply = crate::pages::binary::types::ask(client, "read_class", class::arguments(id, class, offset), executor).await?;
        ClassReply::parse(&reply).map_err(SharedString::from)
    };
    let mut class = match read_class(name, 0).await? {
        ClassReply::Found(class) => *class,
        ClassReply::Missing(message) => return Err(message.into()),
    };
    while let Some(offset) = class.next_slot_offset() {
        match read_class(name, offset).await? {
            ClassReply::Found(page) => class.append_slots(*page),
            ClassReply::Missing(_) => break,
        }
        if class.next_slot_offset() == Some(offset) {
            break;
        }
    }
    let base = match model::primary_base(&class) {
        Some(base) => match read_class(base, 0).await {
            Ok(ClassReply::Found(base)) => Some(*base),
            _ => None,
        },
        None => None,
    };
    let segments = fetch::call(client, "inspect_artifact", overview::inspect_arguments(id, 0), executor, |_| {})
        .await
        .ok()
        .and_then(|reply| Summary::parse(&reply).ok())
        .map(|summary| summary.segments)
        .unwrap_or_default();
    let mut addresses: Vec<u64> = class.vtables.iter().flat_map(|table| table.slots.iter().filter_map(|slot| slot.target)).collect();
    addresses.extend(model::made_at(&class).0);
    addresses.sort_unstable();
    addresses.dedup();
    let mut names = HashMap::new();
    for address in addresses {
        let at = FunctionAt { binary: BinaryRef::Id(id.to_owned()), address };
        if let Ok(reply) = fetch::call(client, "function_at", at.arguments(), executor, |_| {}).await
            && let Some(name) = FunctionExtent::parse(&reply).filter(|extent| extent.start == address).and_then(|extent| extent.name)
        {
            names.insert(address, name);
        }
    }
    Ok(Read { class, base, segments, names })
}

impl Focusable for ClassDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for ClassDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId::page(self.key, &page(&self.name))
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::Box
    }

    fn title(&self, _: &App) -> SharedString {
        text::label(&self.name).into()
    }

    /// A C++ name, in the code font (frame B5).
    fn mono_title(&self, _: &App) -> bool {
        true
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Classes"), Crumb::mono(text::label(&self.name))]
    }

    /// The bar takes the breadcrumb's place (frame B5).
    fn breadcrumb(&self, _: &App) -> bool {
        false
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(page(&self.name))
    }

    fn shown(&self, _: &App) -> Shown {
        let name: SharedString = text::label(&self.name).into();
        Shown { binary: Some(self.key), kind: KIND.name, title: name.clone(), mode: Some("Class"), status: vec![name], ..Shown::default() }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        Some(self.render_bar(&tokens(cx)).into_any_element())
    }
}

impl Render for ClassDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = v_flex()
            .id("binary-class-document")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.panel_bg)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .gap(px(14.))
            .px(px(24.))
            .py(px(16.));
        let state = std::mem::replace(&mut self.state, State::Loading);
        let body = match &state {
            State::Loading => {
                body.child(div().text_size(px(12.5)).text_color(t.text_muted).child(format!("Reading {}…", text::label(&self.name))))
            }
            State::Failed(message) => body.child(div().text_size(px(12.5)).text_color(t.text_muted).child(message.clone())),
            State::Ready(read) => {
                let inherits = self.render_inherits(&read.class, &t, cx);
                let tables: Vec<Div> =
                    read.class.vtables.iter().enumerate().map(|(ix, table)| self.render_table(ix, table, read, &t, cx)).collect();
                let made = self.render_made_at(read, &t, cx);
                let note = read.class.note.clone().filter(|_| read.class.vtables.is_empty());
                body.children(inherits)
                    .children(tables)
                    .children(made)
                    .children(note.map(|note| div().text_size(px(12.)).text_color(t.text_muted).child(note)))
            }
        };
        self.state = state;
        body
    }
}
