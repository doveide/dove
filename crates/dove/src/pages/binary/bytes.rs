//! The Bytes tab (frame A4's bottom panel): the file's bytes around the
//! selected address, sixteen to a row with their address, as hex and as
//! text; the selected instruction's bytes lit and the other instructions
//! of its C line tinted; beside them what the selected bytes are: the
//! instruction, its file offset, its section and what it reads as.
//! Scrolling down reads more.

mod hex;

use std::{collections::HashMap, ops::Range};

use dove_binary::wire::{
    bytes::ReadNativeBytes,
    instructions::{Instruction, InstructionPage, InstructionsAt},
    overview::{self, Segment},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hex::{ROW_BYTES, Run};

use super::{assembly::format, code::fetch, document::function::FunctionDocument};
use crate::{
    binary::session::{BinaryKey, BinarySession, Place, SessionEvent},
    theme::{Tokens, tokens, with_alpha},
};

const ROW: f32 = 20.;
const ADDRESS_WIDTH: f32 = 82.;
const CELL_WIDTH: f32 = 21.;
const CELL_HEIGHT: f32 = 18.;
/// The gap between a row's two halves.
const MID: f32 = 8.;
/// The gap before the text.
const TEXT_GAP: f32 = 16.;
const DUMP_WIDTH: f32 = 566.;
/// Rows shown above the selected one when it is scrolled to.
const ROWS_ABOVE: usize = 2;
/// Bytes per read.
const READ_BYTES: usize = ReadNativeBytes::MAX_LENGTH;
/// Rows left below the view when the next read starts.
const READ_AHEAD_ROWS: usize = 32;
/// The most bytes one view holds.
const MOST_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
enum Progress {
    Loading,
    Idle,
    Failed(SharedString),
}

/// What the selection is: the instruction there and the other
/// instructions of its C line.
#[derive(Clone, Debug, Default, PartialEq)]
struct Selection {
    address: u64,
    /// The instruction's bytes (one byte off code).
    own: Range<u64>,
    related: Vec<Range<u64>>,
    /// The instruction as shown ("cmp rax, -1").
    text: Option<String>,
}

pub struct BytesView {
    session: Entity<BinarySession>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The binary the run is of.
    key: Option<BinaryKey>,
    run: Option<Run>,
    progress: Progress,
    load: Option<Task<()>>,
    /// Instructions read at selected addresses (when no assembly lists
    /// them), by binary and address.
    decoded: HashMap<(BinaryKey, u64), Option<Instruction>>,
    decoding: Option<Task<()>>,
    /// Each binary's segments, for the section.
    segments: HashMap<BinaryKey, Vec<Segment>>,
    reading_segments: Vec<(BinaryKey, Task<()>)>,
    _subscriptions: Vec<Subscription>,
}

impl BytesView {
    pub fn new(session: Entity<BinarySession>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&session, |_, _, cx| cx.notify()),
            cx.subscribe(&session, |this, _, event: &SessionEvent, cx| {
                if let SessionEvent::Closed(key) = *event {
                    this.decoded.retain(|(at, _), _| *at != key);
                    this.segments.remove(&key);
                    if this.key == Some(key) {
                        this.key = None;
                        this.run = None;
                        this.load = None;
                    }
                }
                this.follow(cx);
            }),
        ];
        let mut this = Self {
            session,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            key: None,
            run: None,
            progress: Progress::Idle,
            load: None,
            decoded: HashMap::new(),
            decoding: None,
            segments: HashMap::new(),
            reading_segments: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.follow(cx);
        this
    }

    fn place(&self, cx: &App) -> Option<(BinaryKey, Place)> {
        let binary = self.session.read(cx).active().filter(|binary| binary.is_ready())?;
        Some((binary.key, binary.place.clone()?))
    }

    /// The selected address, or the place's function.
    fn selected(&self, cx: &App) -> Option<(BinaryKey, u64)> {
        let (key, place) = self.place(cx)?;
        Some((key, place.address.or(place.function)?))
    }

    /// The document in front's assembly, when it lists the selection.
    fn assembly(&self, cx: &App) -> Option<Entity<super::AssemblyView>> {
        let panel = super::active_document(&self.session, cx)?;
        let doc = panel.read(cx).document().view().downcast::<FunctionDocument>().ok()?;
        doc.read(cx).assembly().cloned()
    }

    /// What is selected: from the assembly when it lists it, else from the
    /// instruction read at the address.
    fn selection(&self, cx: &App) -> Option<Selection> {
        let (key, address) = self.selected(cx)?;
        if let Some((own, related, text)) = self.assembly(cx).and_then(|assembly| {
            let assembly = assembly.read(cx);
            let (own, related) = assembly.line_ranges(address)?;
            Some((own, related, assembly.instruction_text(address)))
        }) {
            return Some(Selection { address, own, related, text });
        }
        match self.decoded.get(&(key, address)) {
            Some(Some(instruction)) if instruction.contains(address) => {
                let x64 = self
                    .session
                    .read(cx)
                    .get(key)
                    .and_then(|binary| binary.facts.as_ref())
                    .is_none_or(|facts| facts.architecture.contains("64"));
                let runs = format::runs(
                    &format::Shown {
                        text: &instruction.text,
                        address: instruction.address,
                        size: instruction.size,
                        x64,
                        target: instruction.target.as_ref().map(|target| target.address),
                        target_name: instruction.target.as_ref().and_then(|target| target.name.as_deref()),
                    },
                    &|_| None,
                );
                let text = format::text(&runs);
                let text = text.split("   ; ").next().unwrap_or_default().split("  \u{2192} ").next().unwrap_or_default().to_owned();
                Some(Selection { address, own: instruction.address..instruction.end(), related: Vec::new(), text: Some(text) })
            }
            _ => Some(Selection { address, own: address..address + 1, related: Vec::new(), text: None }),
        }
    }

    /// Show the selected address: read around it unless it is read already.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some((key, address)) = self.selected(cx) else {
            cx.notify();
            return;
        };
        self.read_segments(key, cx);
        self.decode(key, address, cx);
        let held = self.key == Some(key) && self.run.as_ref().is_some_and(|run| run.contains(address));
        if !held {
            self.key = Some(key);
            self.run = Some(Run::new(hex::start_for(address)));
            self.progress = Progress::Idle;
            self.load = None;
            self.read_more(cx);
        } else {
            self.reveal(cx);
        }
        cx.notify();
    }

    /// Read the instruction at `address` when no assembly lists it.
    fn decode(&mut self, key: BinaryKey, address: u64, cx: &mut Context<Self>) {
        if self.decoded.contains_key(&(key, address))
            || self.assembly(cx).is_some_and(|assembly| assembly.read(cx).line_ranges(address).is_some())
        {
            return;
        }
        let Some((client, binary_id)) =
            self.session.read(cx).get(key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let executor = cx.background_executor().clone();
        self.decoding = Some(cx.spawn(async move |this, cx| {
            let arguments = InstructionsAt { binary_id, address, count: 1 }.arguments();
            let instruction = fetch::call(&client, "instructions_at", arguments, &executor, |_| {})
                .await
                .ok()
                .and_then(|reply| InstructionPage::parse(&reply).instructions.into_iter().next());
            let _ = this.update(cx, |this, cx| {
                this.decoded.insert((key, address), instruction);
                cx.notify();
            });
        }));
    }

    /// The binary's segments, once, for the inspector's section.
    fn read_segments(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if self.segments.contains_key(&key) || self.reading_segments.iter().any(|(at, _)| *at == key) {
            return;
        }
        let Some((client, binary_id)) =
            self.session.read(cx).get(key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let executor = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            let reply = fetch::call(&client, "inspect_artifact", overview::inspect_arguments(&binary_id, 0), &executor, |_| {}).await;
            let segments =
                reply.ok().and_then(|reply| overview::Summary::parse(&reply).ok()).map(|summary| summary.segments).unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.reading_segments.retain(|(at, _)| *at != key);
                this.segments.insert(key, segments);
                cx.notify();
            });
        });
        self.reading_segments.push((key, task));
    }

    /// Read the next bytes of the run.
    fn read_more(&mut self, cx: &mut Context<Self>) {
        if self.progress == Progress::Loading || matches!(self.progress, Progress::Failed(_)) {
            return;
        }
        let (Some(key), Some(run)) = (self.key, self.run.as_ref()) else {
            return;
        };
        if run.ended || run.bytes.len() >= MOST_BYTES {
            return;
        }
        let Some((client, binary_id)) =
            self.session.read(cx).get(key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let request = ReadNativeBytes { binary_id, address: run.end(), length: READ_BYTES };
        let first = run.bytes.is_empty();
        self.progress = Progress::Loading;
        let executor = cx.background_executor().clone();
        self.load = Some(cx.spawn(async move |this, cx| {
            let read = fetch::call(&client, "read_native_bytes", request.arguments(), &executor, |_| {})
                .await
                .and_then(|reply| request.parse(&reply).map_err(SharedString::from));
            let _ = this.update(cx, |this, cx| {
                if this.key != Some(key) || this.run.as_ref().is_none_or(|run| run.end() != request.address) {
                    return;
                }
                match read {
                    Ok(read) => {
                        if let Some(run) = this.run.as_mut() {
                            run.push(read);
                        }
                        this.progress = Progress::Idle;
                        if first {
                            this.reveal(cx);
                        }
                    }
                    // The block before the address may not be in the file:
                    // start at the address's own row instead.
                    Err(_) if first && this.retry_closer(cx) => {}
                    Err(message) => this.progress = Progress::Failed(message),
                }
                cx.notify();
            });
        }));
    }

    /// After a failed first read, read from the selected address's row if
    /// the run started before it. True when it did.
    fn retry_closer(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((_, address)) = self.selected(cx) else {
            return false;
        };
        let closer = address - address % ROW_BYTES as u64;
        if self.run.as_ref().is_none_or(|run| run.start >= closer) {
            return false;
        }
        self.run = Some(Run::new(closer));
        self.progress = Progress::Idle;
        self.read_more(cx);
        true
    }

    /// Scroll so the selected row is the third shown, as A4 has it.
    fn reveal(&mut self, cx: &mut Context<Self>) {
        if let Some((_, address)) = self.selected(cx)
            && let Some(row) = self.run.as_ref().and_then(|run| run.row_of(address))
        {
            self.scroll.scroll_to_item_strict(row.saturating_sub(ROWS_ABOVE), ScrollStrategy::Top);
        }
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.progress = Progress::Idle;
        if self.run.as_ref().is_some_and(|run| run.bytes.is_empty()) {
            self.run = None;
            self.key = None;
            self.follow(cx);
        } else {
            self.read_more(cx);
        }
        cx.notify();
    }

    fn click_byte(&mut self, address: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        if let Some(key) = self.key {
            self.session.update(cx, |session, cx| session.select(key, address, cx));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        let step: i64 = match keystroke.key.as_str() {
            "left" => -1,
            "right" => 1,
            "up" => -(ROW_BYTES as i64),
            "down" => ROW_BYTES as i64,
            _ => return,
        };
        let (Some((key, address)), Some(run)) = (self.selected(cx), self.run.as_ref()) else {
            return;
        };
        let Some(next) = address.checked_add_signed(step).filter(|next| run.contains(*next)) else {
            return;
        };
        cx.stop_propagation();
        if let Some(row) = run.row_of(next) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.session.update(cx, |session, cx| session.select(key, next, cx));
    }

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let Some(run) = self.run.as_ref() else {
            return Vec::new();
        };
        let near_end = range.end + READ_AHEAD_ROWS >= run.rows();
        let selection = self.selection(cx);
        let rows: Vec<AnyElement> =
            range.filter(|row| *row < run.rows()).map(|row| render_row(run, row, selection.as_ref(), &t, cx)).collect();
        if near_end {
            self.read_more(cx);
        }
        rows
    }

    fn render_inspector(&self, run: &Run, selection: Option<&Selection>, t: &Tokens, cx: &Context<Self>) -> impl IntoElement + use<> {
        let mut body = v_flex().flex_1().min_w_0().h_full().gap(px(6.)).pt(px(2.)).pl(px(14.)).border_l_1().border_color(t.veil(0x12));
        let Some(selection) = selection.filter(|selection| run.contains(selection.address)) else {
            return body.child(div().text_size(px(11.5)).text_color(t.text_muted).child("Select a byte to see what it is."));
        };
        let start = selection.own.start.max(run.start);
        let bytes = run.bytes_at(start, (selection.own.end - start) as usize).to_vec();
        let section = self.key.and_then(|key| self.segments.get(&key)).and_then(|segments| {
            segments
                .iter()
                .find(|segment| {
                    segment.address.is_some_and(|base| (base..base + segment.memory_size.max(segment.file_size)).contains(&start))
                })
                .map(|segment| format!("{}  {}", dove_binary::wire::text::label(&segment.name), segment.permissions()))
        });
        let mut fields: Vec<(String, String)> = Vec::new();
        fields.extend(selection.text.clone().map(|text| ("Instruction".to_owned(), text)));
        fields.extend(run.file_offset(start).map(|offset| ("File offset".to_owned(), format!("0x{offset:x}"))));
        fields.extend(section.map(|section| ("Section".to_owned(), section)));
        fields.extend(hex::values(&bytes));
        let spaced: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(" ");
        body =
            body.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(format!(
                "{} at 0x{start:x}",
                if bytes.len() == 1 { "1 byte".to_owned() } else { format!("{} bytes", bytes.len()) }
            )))
            .children(fields.into_iter().map(|(label, value)| field(label, value, t)));
        body.child(
            h_flex()
                .pt(px(4.))
                .gap(px(12.))
                .text_size(px(11.5))
                .child(
                    div()
                        .id("binary-bytes-copy")
                        .cursor_pointer()
                        .text_color(t.link)
                        .hover(|style| style.underline())
                        .child("Copy bytes")
                        .on_click({
                            let spaced = spaced.clone();
                            move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(spaced.clone()))
                        }),
                )
                .child(
                    div()
                        .id("binary-bytes-find")
                        .cursor_pointer()
                        .text_color(t.text_secondary)
                        .hover(|style| style.text_color(t.text))
                        .child("Find these bytes")
                        .on_click(cx.listener(move |_, _, window, cx| {
                            window.dispatch_action(Box::new(super::sidebar::FindBytesFor { hex: spaced.clone() }), cx);
                        })),
                ),
        )
    }
}

fn field(label: String, value: String, t: &Tokens) -> Div {
    h_flex().w_full().gap(px(8.)).text_size(px(11.5)).child(div().flex_none().w(px(92.)).text_color(t.text_muted).child(label)).child(
        div()
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .font_family(t.mono_font.clone())
            .text_color(t.text)
            .child(value),
    )
}

fn render_row(run: &Run, row: usize, selection: Option<&Selection>, t: &Tokens, cx: &Context<BytesView>) -> AnyElement {
    let address = run.row_address(row);
    let bytes = run.row(row);
    let cells = (0..ROW_BYTES).map(|column| {
        let byte_address = address + column as u64;
        let byte = bytes.get(column).copied();
        let own = selection.is_some_and(|selection| selection.own.contains(&byte_address));
        let related = !own && selection.is_some_and(|selection| selection.related.iter().any(|range| range.contains(&byte_address)));
        h_flex()
            .id(("binary-byte", column))
            .flex_none()
            .w(px(CELL_WIDTH))
            .h(px(CELL_HEIGHT))
            .justify_center()
            .rounded(px(3.))
            .when(column == ROW_BYTES / 2, |this| this.ml(px(MID)))
            .when(own, |this| this.bg(with_alpha(t.accent, 0x59)))
            .when(related, |this| this.bg(with_alpha(t.accent, 0x24)))
            .text_color(match byte {
                _ if own => t.text,
                _ if related => t.syntax.byte_related,
                Some(0) | None => t.line_number,
                Some(_) => t.text_secondary,
            })
            .child(byte.map(|byte| format!("{byte:02x}")).unwrap_or_default())
            .when(byte.is_some(), |this| {
                this.cursor_pointer().on_click(cx.listener(move |this, _, window, cx| this.click_byte(byte_address, window, cx)))
            })
    });
    let text: String = bytes.iter().map(|byte| hex::printable(*byte)).collect();
    h_flex()
        .id(("binary-bytes-row", row))
        .h(px(ROW))
        .w(px(DUMP_WIDTH))
        .flex_none()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .whitespace_nowrap()
        .child(div().flex_none().w(px(ADDRESS_WIDTH)).text_size(px(11.)).text_color(t.syntax.address).child(format!("{address:x}")))
        .children(cells)
        .child(div().flex_none().w(px(TEXT_GAP)))
        .child(div().flex_none().text_color(t.text_muted).child(text))
        .into_any_element()
}

impl Render for BytesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if let Some(state) = super::binary_state("binary-bytes-state", &self.session, &t, cx) {
            return state.into_any_element();
        }
        let selected = self.selected(cx).map(|(_, address)| address);
        let Some(run) = self.run.as_ref().filter(|_| selected.is_some()) else {
            return super::empty_state(
                "binary-bytes-state",
                IconName::Binary,
                "No address selected".into(),
                "Pick a function, or select a line in C or Assembly.".into(),
                &t,
            )
            .into_any_element();
        };
        if run.bytes.is_empty() {
            return match &self.progress {
                Progress::Failed(message) => fetch::failure(
                    "binary-bytes-failed",
                    format!("No file bytes at 0x{:x}", selected.unwrap_or_default()).into(),
                    format!("{message}. Uninitialised data and addresses outside the image have no bytes in the file.").into(),
                    cx.listener(|this, _, _, cx| this.retry(cx)),
                    &t,
                )
                .into_any_element(),
                _ => fetch::progress("binary-bytes-loading", "Reading bytes…".into(), None, &t).into_any_element(),
            };
        }
        let selection = self.selection(cx);
        let inspector = self.render_inspector(run, selection.as_ref(), &t, cx);
        let footer = match &self.progress {
            Progress::Failed(message) => Some(format!("Reading stopped: {message}")),
            _ if run.ended => Some(format!("The file's bytes end at 0x{:x}.", run.end())),
            _ => None,
        };
        let rows = run.rows();
        h_flex()
            .id("binary-bytes")
            .key_context("BinaryBytes")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .pt(px(8.))
            .pb(px(8.))
            .pl(px(14.))
            .pr(px(12.))
            .child(
                v_flex()
                    .flex_none()
                    .w(px(DUMP_WIDTH))
                    .h_full()
                    // A4 centres its eight rows in the body.
                    .pt(px(9.))
                    .child(
                        uniform_list("binary-bytes-rows", rows, cx.processor(|this, range, _, cx| this.render_rows(range, cx)))
                            .flex_1()
                            .track_scroll(&self.scroll),
                    )
                    .children(footer.map(|footer| div().flex_none().py(px(2.)).text_size(px(11.5)).text_color(t.text_muted).child(footer))),
            )
            .child(inspector)
            .into_any_element()
    }
}
