//! A function document as assembly (frame A4): the function's instructions
//! from its start to its end, decoded from the file, each with its address,
//! bytes, mnemonic and operands as the design writes them ([`format`]),
//! the argument it sets for a call ([`args`]), the C line it belongs to
//! ([`lines`]), and jump arrows in the lane. The row at the session's
//! selected address is lit and the other instructions of its C line
//! tinted, so C and assembly follow each other. An address comment shows
//! as its own row.
//!
//! Patching (frame C4): Enter or a double click types over the selected
//! instruction. The field assembles as you type and says what fills the
//! gap; Enter saves the change into the patch being edited
//! ([`super::patch`]), Esc leaves. Changed instructions show their new
//! bytes.

mod args;
pub mod format;
mod layout;
mod lines;

use std::{collections::HashMap, time::Duration};

use dove_binary::wire::{
    Status,
    instructions::{FunctionAt, FunctionExtent, Instruction, InstructionPage, InstructionsAt},
    patch::{Assemble, Assembled, Change, Op},
    prototypes,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use layout::{ArrowPart, ArrowRow};

use super::{
    CodeView, ShowCode,
    code::{CodeEvent, fetch},
    patch::{Draft, PatchSet, Patches, next_name},
};
use crate::{
    binary::{
        Comment, CopyAddress, FindReferences, FollowCall, Rename, SetType, StepInto, StepOver,
        learn::{AddressComment, Learn, State},
        session::{BinaryKey, BinarySession, SessionEvent},
    },
    theme::{Tokens, tokens, with_alpha},
};

/// A listing row's height.
const ROW: f32 = 20.;
/// The room under a row being typed over, for the assemble note.
const NOTE_ROOM: f32 = 36.;
/// The jump arrows' lane.
const LANE: f32 = 44.;
const ADDRESS_WIDTH: f32 = 80.;
const BYTES_WIDTH: f32 = 168.;
const MNEMONIC_WIDTH: f32 = 54.;
const LINE_WIDTH: f32 = 56.;
const FIELD_WIDTH: f32 = 300.;
/// Where code starts: the lane, address and bytes.
const CODE_X: f32 = LANE + ADDRESS_WIDTH + BYTES_WIDTH;
/// Bytes shown per instruction before `…`.
const SHOWN_BYTES: usize = 8;
/// Instructions read when the function's end is unknown.
const UNKNOWN_END_ROWS: usize = 512;
/// The most instructions a listing holds.
const MOST_ROWS: usize = 50_000;
/// How long typing rests before the field is assembled.
const ASSEMBLE_DELAY: Duration = Duration::from_millis(150);
/// The arrows' lanes in the lane column, inner first (frame A4 draws two:
/// x 26 and 12).
const LANE_X: [f32; layout::MAX_LANES] = [26., 12., 19., 5.];

#[derive(Clone, Debug, PartialEq)]
enum Progress {
    Loading,
    Idle,
    Failed(SharedString),
}

/// The function's instructions, as far as they loaded, and what is read
/// from them.
#[derive(Default)]
struct Listing {
    extent: Option<FunctionExtent>,
    instructions: Vec<Instruction>,
    arrows: Vec<ArrowRow>,
    /// A row starts a block: a branch lands on it or the one before left.
    starts: Vec<bool>,
    /// The argument each row sets for a call (`lpSecurityAttributes`).
    arguments: HashMap<usize, (String, usize)>,
    /// Each row's C line (from 1).
    lines: Vec<Option<usize>>,
    progress: Option<Progress>,
    status: Status,
    warnings: Vec<String>,
    /// Why the listing stops where it does, when not at the function's end.
    note: Option<String>,
}

/// What a listing row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Instruction(usize),
    /// A change of the open patch at instruction `row`: its `index`th
    /// assembled instruction, or (`None`) the nops after them.
    Patched {
        row: usize,
        change: usize,
        index: Option<usize>,
    },
    /// Address comment `comment` after instruction `row`.
    Comment {
        row: usize,
        comment: usize,
    },
}

/// What a row's field writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    /// The instruction typed over, into the patch.
    Patch,
    /// The comment at the instruction (`;`).
    Comment,
    /// The name of the function at `address` (`N`).
    Rename { address: u64 },
}

/// Typing in a row.
struct Edit {
    kind: EditKind,
    row: usize,
    address: u64,
    input: Entity<InputState>,
    /// What the text assembles to: the new bytes and the note, or why not.
    assembled: Option<Result<(String, String), SharedString>>,
    saving: bool,
    assembling: Option<Task<()>>,
    _subscription: Subscription,
}

pub struct AssemblyView {
    session: Entity<BinarySession>,
    key: BinaryKey,
    /// The function's start.
    function: u64,
    code: Entity<CodeView>,
    learn: Entity<Learn>,
    patches: Entity<Patches>,
    focus_handle: FocusHandle,
    list: ListState,
    listing: Listing,
    items: Vec<Item>,
    comments: Vec<AddressComment>,
    /// The open patch's changes, as the rows show them.
    patched: Vec<Change>,
    /// x86-64 code: bare bracketed addresses are RIP-relative.
    listing_x64: bool,
    /// The viewport height a place (a jump, a show) was put a third down
    /// for: put there again when the height changes (the bottom panel
    /// opening under it, A4), until you scroll or pick a row.
    placed: Option<Pixels>,
    edit: Option<Edit>,
    load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for AssemblyView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AssemblyView {
    /// The assembly of the function at `address` in `key`, for its
    /// document; `code` is the same document's C.
    pub fn for_function(
        session: Entity<BinarySession>,
        key: BinaryKey,
        address: u64,
        code: Entity<CodeView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let learn = Learn::of(&session, cx);
        let patches = Patches::of(&session, cx);
        let subscriptions = vec![
            cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| match *event {
                SessionEvent::Ready(at) if at == key => this.start(cx),
                SessionEvent::Selected(at) if at == key => this.reveal(cx),
                SessionEvent::Navigated(at) if at == key => this.reveal_place(cx),
                _ => {}
            }),
            cx.subscribe(&code, |this, _, event: &CodeEvent, cx| {
                if *event == CodeEvent::Loaded {
                    this.derive(cx);
                }
            }),
            cx.observe(&learn, |this, _, cx| this.rebuild(cx)),
            cx.observe(&patches, |this, _, cx| this.rebuild(cx)),
        ];
        let mut this = Self {
            session,
            key,
            function: address,
            code,
            learn,
            patches,
            focus_handle: cx.focus_handle(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            listing: Listing::default(),
            items: Vec::new(),
            comments: Vec::new(),
            patched: Vec::new(),
            listing_x64: true,
            placed: None,
            edit: None,
            load: None,
            _subscriptions: subscriptions,
        };
        let weak = cx.weak_entity();
        this.list.set_scroll_handler(move |_, _, cx| {
            let _ = weak.update(cx, |this, _| this.placed = None);
        });
        this.start(cx);
        this
    }

    /// The address the session selected in this function.
    fn selected(&self, cx: &App) -> Option<u64> {
        let binary = self.session.read(cx).get(self.key)?;
        binary.place.as_ref().filter(|place| place.function == Some(self.function))?.address
    }

    /// Where `address`'s instruction is in the file, once it is listed.
    pub fn file_offset(&self, address: u64) -> Option<u64> {
        let instruction = self.listing.instructions.get(layout::row_at(&self.listing.instructions, address)?)?;
        Some(instruction.file_offset? + (address - instruction.address))
    }

    /// The bytes of the instruction at `address` and of the other
    /// instructions of its C line, once it is listed (the Bytes tab's
    /// lit and tinted bytes).
    pub fn line_ranges(&self, address: u64) -> Option<(std::ops::Range<u64>, Vec<std::ops::Range<u64>>)> {
        let instructions = &self.listing.instructions;
        let row = layout::row_at(instructions, address)?;
        let own = instructions[row].address..instructions[row].end();
        let related = match self.listing.lines.get(row).copied().flatten() {
            Some(line) => instructions
                .iter()
                .zip(&self.listing.lines)
                .enumerate()
                .filter(|(at, (_, of))| *at != row && **of == Some(line))
                .map(|(_, (instruction, _))| instruction.address..instruction.end())
                .collect(),
            None => Vec::new(),
        };
        Some((own, related))
    }

    /// The listed instruction at `address`, as shown ("cmp rax, -1").
    pub fn instruction_text(&self, address: u64) -> Option<String> {
        let row = layout::row_at(&self.listing.instructions, address)?;
        let runs = self.runs(row);
        Some(format::text(&runs).split("   ; ").next().unwrap_or_default().split("  \u{2192} ").next().unwrap_or_default().to_owned())
    }

    /// A patch of this function is open (the composer's chip says "patch").
    pub fn patching(&self, cx: &App) -> bool {
        self.patches.read(cx).open_in(self.key, self.function, cx).is_some()
    }

    /// The status bar's words while a patch of this function is edited
    /// ("Patch default-utf8 · draft"); none otherwise.
    pub fn status_words(&self, cx: &App) -> Option<Vec<SharedString>> {
        let set = self.patches.read(cx).open_in(self.key, self.function, cx)?;
        let set = set.read(cx);
        let state = set.state_words();
        let state = state.split(" · ").next().unwrap_or("draft");
        Some(vec![format!("Patch {} · {state}", set.name).into()])
    }

    fn x64(&self, cx: &App) -> bool {
        self.session.read(cx).get(self.key).is_none_or(|binary| binary.is_x64())
    }

    /// A state shown instead of the listing keeps the view's focus: Tab
    /// focuses it before its instructions come, and the focus of a view
    /// not drawn is lost.
    fn holding_focus(&self, state: AnyElement) -> AnyElement {
        div().size_full().key_context("BinaryDocument BinaryAssembly").track_focus(&self.focus_handle).child(state).into_any_element()
    }

    /// Read the function's extent, then its instructions page by page.
    fn start(&mut self, cx: &mut Context<Self>) {
        if self.listing.progress.is_some() {
            return;
        }
        let Some((client, binary_id, reference)) = self
            .session
            .read(cx)
            .get(self.key)
            .filter(|binary| binary.is_ready())
            .and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?, binary.reference()?)))
        else {
            return;
        };
        self.listing = Listing { progress: Some(Progress::Loading), ..Listing::default() };
        let executor = cx.background_executor().clone();
        let start = self.function;
        self.load = Some(cx.spawn(async move |this, cx| {
            let extent =
                fetch::call(&client, "function_at", FunctionAt { binary: reference, address: start }.arguments(), &executor, |_| {})
                    .await
                    .ok()
                    .and_then(|reply| FunctionExtent::parse(&reply))
                    .filter(|extent| extent.start <= start && start < extent.end);
            let end = extent.as_ref().map(|extent| extent.end);
            let _ = this.update(cx, |this, cx| {
                if end.is_none() {
                    this.listing.note =
                        Some(format!("Dove doesn't know where this function ends: the first {UNKNOWN_END_ROWS} instructions."));
                }
                this.listing.extent = extent;
                cx.notify();
            });
            let mut address = start;
            let mut read = 0;
            loop {
                let arguments = InstructionsAt { binary_id: binary_id.clone(), address, count: InstructionsAt::MAX_COUNT }.arguments();
                let page = match fetch::call(&client, "instructions_at", arguments, &executor, |_| {}).await {
                    Ok(reply) => InstructionPage::parse(&reply),
                    Err(message) => {
                        let _ = this.update(cx, |this, cx| {
                            this.listing.progress = Some(Progress::Failed(message));
                            cx.notify();
                        });
                        return;
                    }
                };
                let rows: Vec<Instruction> =
                    page.instructions.into_iter().filter(|row| row.address >= address && end.is_none_or(|end| row.address < end)).collect();
                read += rows.len();
                let next = page.next_address.filter(|next| *next > address);
                let done = rows.is_empty()
                    || next.is_none_or(|next| end.is_some_and(|end| next >= end))
                    || (end.is_none() && read >= UNKNOWN_END_ROWS)
                    || read >= MOST_ROWS;
                let kept = this.update(cx, |this, cx| {
                    let first = this.listing.instructions.is_empty();
                    this.listing.instructions.extend(rows);
                    if page.status == Status::Partial {
                        this.listing.status = Status::Partial;
                    }
                    for warning in page.warnings {
                        if !this.listing.warnings.contains(&warning) {
                            this.listing.warnings.push(warning);
                        }
                    }
                    if done {
                        this.listing.progress = Some(Progress::Idle);
                        if read >= MOST_ROWS {
                            this.listing.note = Some(format!("Showing the first {MOST_ROWS} instructions."));
                        }
                    }
                    this.derive(cx);
                    // Placed once, kept in view after (you may scroll
                    // while the rest comes).
                    if first || (done && this.placed.is_some()) {
                        this.reveal_place(cx);
                    } else if done {
                        this.reveal(cx);
                    }
                });
                if done || kept.is_err() {
                    return;
                }
                address = next.unwrap_or(address);
                // Yield between pages so other calls get the engine.
                executor.timer(Duration::from_millis(1)).await;
            }
        }));
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.listing.progress = None;
        self.start(cx);
        cx.notify();
    }

    /// What the rows are read as: arrows, blocks, arguments, C lines.
    fn derive(&mut self, cx: &mut Context<Self>) {
        let format = self.session.read(cx).get(self.key).and_then(|binary| binary.facts.as_ref()).map(|facts| facts.format.to_string());
        let x64 = self.x64(cx);
        let instructions = &self.listing.instructions;
        let arrows = layout::arrows(instructions);
        let starts = layout::block_starts(instructions, &arrows);
        let ends: Vec<bool> = instructions.iter().map(layout::leaves).collect();
        let calls: Vec<bool> =
            instructions.iter().map(|instruction| format::split(&instruction.text).0.to_ascii_lowercase().contains("call")).collect();
        let arguments = match (&format, x64) {
            (Some(format), true) => {
                let rows: Vec<args::Row> = instructions
                    .iter()
                    .enumerate()
                    .map(|(row, instruction)| args::Row {
                        text: &instruction.text,
                        ends_run: ends[row],
                        starts_run: starts[row],
                        call: calls[row],
                    })
                    .collect();
                let parameters: HashMap<usize, Vec<String>> = instructions
                    .iter()
                    .enumerate()
                    .filter(|(row, _)| calls[*row])
                    .filter_map(|(row, instruction)| {
                        let name = instruction.target.as_ref()?.name.as_deref()?;
                        Some((row, prototypes::parameter_names(format, name)?))
                    })
                    .collect();
                let convention = if format.eq_ignore_ascii_case("pe") { args::Convention::MicrosoftX64 } else { args::Convention::SysV };
                args::argument_names(&rows, &parameters, convention)
            }
            _ => HashMap::new(),
        };
        let line_rows: Vec<lines::Row> = instructions
            .iter()
            .enumerate()
            .map(|(row, instruction)| lines::Row { address: instruction.address, ends_run: ends[row], starts_run: starts[row] })
            .collect();
        let mut lines = lines::lines_of(&line_rows, self.code.read(cx).lines());
        // An argument's setup belongs to its call's line.
        for (row, (_, call)) in &arguments {
            if let Some(line) = lines.get(*call).copied().flatten() {
                lines[*row] = Some(line);
            }
        }
        self.listing_x64 = x64;
        self.listing.arrows = arrows;
        self.listing.starts = starts;
        self.listing.arguments = arguments;
        self.listing.lines = lines;
        self.rebuild(cx);
    }

    /// The rows: instructions, the open patch's changes in their place, and
    /// address comments after their instruction.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let instructions = &self.listing.instructions;
        let range = instructions.first().map_or(0, |first| first.address)..instructions.last().map_or(0, Instruction::end);
        self.comments =
            self.learn.read(cx).address_comments(self.key).into_iter().filter(|comment| range.contains(&comment.address)).collect();
        let set = self.patches.read(cx).open_in(self.key, self.function, cx);
        let changes: Vec<Change> = set.map(|set| set.read(cx).changes.clone()).unwrap_or_default();
        let mut items = Vec::with_capacity(instructions.len() + self.comments.len());
        let mut row = 0;
        while row < instructions.len() {
            let instruction = &instructions[row];
            match changes.iter().position(|change| change.address == instruction.address) {
                Some(index) => {
                    let change = &changes[index];
                    items.extend((0..change.instructions.len()).map(|at| Item::Patched { row, change: index, index: Some(at) }));
                    if change.padding > 0 {
                        items.push(Item::Patched { row, change: index, index: None });
                    }
                    // Past the instructions the change replaced.
                    let end = change.address + change.length;
                    while row < instructions.len() && instructions[row].address < end {
                        row += 1;
                    }
                }
                None => {
                    items.push(Item::Instruction(row));
                    for (comment, _) in self.comments.iter().enumerate().filter(|(_, comment)| instruction.contains(comment.address)) {
                        items.push(Item::Comment { row, comment });
                    }
                    row += 1;
                }
            }
        }
        if items != self.items {
            let old = self.items.len();
            // Splicing every row puts the list back at its top.
            let top = self.list.logical_scroll_top();
            self.items = items;
            self.list.splice(0..old, self.items.len());
            self.list.scroll_to(top);
        }
        self.patched = changes;
        cx.notify();
    }

    /// Scroll to the row holding the selected address.
    fn reveal(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = self.selected(cx).and_then(|address| self.item_of(address)) {
            self.list.scroll_to_reveal_item(item);
        }
        cx.notify();
    }

    /// A place came here (a jump, a show, opening at an address): its row a
    /// third of the way down with the instructions before it (C4's patched
    /// load, A4's compare, still in sight when the bottom panel opens under
    /// them); from the top when it is in the first third.
    fn reveal_place(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected(cx).and_then(|address| self.item_of(address)) else {
            self.placed = None;
            return self.reveal(cx);
        };
        // Not laid out yet (zero): placed again once it is.
        let height = self.list.viewport_bounds().size.height;
        let visible = (f32::from(height) / ROW).max(8.) as usize;
        let top = item.saturating_sub(visible / 3);
        self.list.scroll_to(ListOffset { item_ix: top, offset_in_item: px(0.) });
        self.placed = Some(height);
        cx.notify();
    }

    fn item_of(&self, address: u64) -> Option<usize> {
        let row = layout::row_at(&self.listing.instructions, address)?;
        self.items.iter().position(|item| match *item {
            Item::Instruction(at) | Item::Patched { row: at, .. } => at == row,
            Item::Comment { .. } => false,
        })
    }

    fn click_row(&mut self, row: usize, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.placed = None;
        let Some(address) = self.listing.instructions.get(row).map(|instruction| instruction.address) else {
            return;
        };
        self.session.update(cx, |session, cx| session.select(self.key, address, cx));
        if event.click_count() == 2 {
            self.begin_edit(row, EditKind::Patch, window, cx);
        }
    }

    /// The selected instruction's row.
    fn selected_row(&self, cx: &App) -> Option<usize> {
        self.selected(cx).and_then(|address| layout::row_at(&self.listing.instructions, address))
    }

    /// Enter (Follow the call): the selected instruction's call or branch
    /// target.
    fn follow_selected(&mut self, cx: &mut Context<Self>) {
        let target = self.selected_row(cx).and_then(|row| self.listing.instructions[row].target.as_ref().map(|target| target.address));
        if let Some(target) = target {
            self.follow_target(target, cx);
        }
    }

    /// F8: the next instruction (nothing runs). F7: into the call on the
    /// selected instruction, at the callee's entry, else as F8.
    fn step(&mut self, into: bool, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else { return };
        let instruction = &self.listing.instructions[row];
        if into
            && let Some(target) =
                instruction.target.as_ref().filter(|_| format::split(&instruction.text).0.to_ascii_lowercase().contains("call"))
        {
            let address = target.address;
            self.follow_target(address, cx);
            return;
        }
        if let Some(next) = self.listing.instructions.get(row + 1).map(|instruction| instruction.address) {
            self.session.update(cx, |session, cx| session.select(self.key, next, cx));
        }
    }

    /// X: who refers to the selected instruction's target, else to it.
    fn references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else { return };
        let instruction = &self.listing.instructions[row];
        let (address, name) = match &instruction.target {
            Some(target) => (target.address, target.name.clone().map(SharedString::from)),
            None => (instruction.address, None),
        };
        super::references::show_for(&self.session, self.key, address, name, window, cx);
    }

    /// Ctrl Shift C: the selected instruction's address.
    fn copy_address(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else { return };
        let address = self.listing.instructions[row].address;
        cx.write_to_clipboard(ClipboardItem::new_string(dove_binary::wire::hex(address)));
    }

    /// N: rename the function the selected call or branch reaches, else
    /// this one.
    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row(cx) else { return };
        let address = match &self.listing.instructions[row].target {
            Some(target) if layout::row_at(&self.listing.instructions, target.address).is_none() => target.address,
            _ => self.function,
        };
        self.begin_edit(row, EditKind::Rename { address }, window, cx);
    }

    /// Write a comment or a name the field holds, as yours.
    fn annotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.as_mut() else { return };
        if edit.saving {
            return;
        }
        let value = edit.input.read(cx).value().trim().to_owned();
        let annotation = match edit.kind {
            EditKind::Comment if value.is_empty() => {
                serde_json::json!({"kind": "address_comment", "address": dove_binary::wire::hex(edit.address), "op": "remove"})
            }
            EditKind::Comment => {
                serde_json::json!({"kind": "address_comment", "address": dove_binary::wire::hex(edit.address), "value": value})
            }
            EditKind::Rename { address } if !value.is_empty() && !value.contains(char::is_whitespace) => {
                serde_json::json!({"kind": "function_name", "address": dove_binary::wire::hex(address), "value": value})
            }
            EditKind::Rename { .. } => {
                edit.assembled = Some(Err("A name is letters, digits and _, without spaces.".into()));
                cx.notify();
                return;
            }
            EditKind::Patch => return,
        };
        let Some((client, binary_id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        edit.saving = true;
        let arguments = dove_binary::wire::annotations::annotate_arguments(
            &binary_id,
            vec![annotation],
            dove_binary::wire::annotations::By::User,
            None,
        );
        let (learn, key) = (self.learn.clone(), self.key);
        cx.spawn_in(window, async move |this, cx| {
            let reply =
                client.call("annotate", arguments).await.map_err(|error| SharedString::from(crate::binary::session::call_message(&error)));
            let refused = match &reply {
                Ok(reply) if reply["status"] == "applied" || reply["status"] == "unchanged" => None,
                Ok(reply) => {
                    Some(SharedString::from(dove_binary::wire::text::label(reply["message"].as_str().unwrap_or("The change was refused."))))
                }
                Err(message) => Some(message.clone()),
            };
            let _ = this.update_in(cx, |this, window, cx| match refused {
                None => {
                    learn.update(cx, |learn, cx| learn.refresh(key, cx));
                    this.end_edit(window, cx);
                }
                Some(message) => {
                    if let Some(edit) = this.edit.as_mut() {
                        edit.saving = false;
                        edit.assembled = Some(Err(message));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Follow a branch or call: inside the listing it selects the target,
    /// outside it goes to the function holding it.
    fn follow_target(&mut self, address: u64, cx: &mut Context<Self>) {
        let inside = layout::row_at(&self.listing.instructions, address).is_some();
        self.session.update(cx, |session, cx| {
            if inside {
                session.select(self.key, address, cx);
            } else {
                session.show(self.key, crate::binary::session::Target { function: None, address: Some(address) }, cx).detach();
            }
        });
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.edit.is_some() {
            if keystroke.key == "escape" {
                cx.stop_propagation();
                self.end_edit(window, cx);
            }
            return;
        }
        if keystroke.modifiers.modified() {
            return;
        }
        let current = self.selected(cx).and_then(|address| layout::row_at(&self.listing.instructions, address));
        let last = self.listing.instructions.len().saturating_sub(1);
        let row = match (keystroke.key.as_str(), current) {
            ("down", Some(row)) => (row + 1).min(last),
            ("up", Some(row)) => row.saturating_sub(1),
            ("down" | "up", None) if !self.listing.instructions.is_empty() => 0,
            _ => return,
        };
        cx.stop_propagation();
        self.placed = None;
        if let Some(address) = self.listing.instructions.get(row).map(|instruction| instruction.address) {
            self.session.update(cx, |session, cx| session.select(self.key, address, cx));
        }
    }

    // ---- Typing over an instruction (frame C4) ----

    fn begin_edit(&mut self, row: usize, kind: EditKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(instruction) = self.listing.instructions.get(row) else { return };
        let address = instruction.address;
        if let Some(old) = self.edit.take()
            && let Some(item) = self.item_of(old.address)
        {
            self.list.remeasure_items(item..item + 1);
        }
        let text = match kind {
            // A changed instruction edits its new text.
            EditKind::Patch => {
                match self.patched.iter().find(|change| change.address == address).and_then(|change| change.source.clone()) {
                    Some(source) => source,
                    None => self.instruction_text(address).unwrap_or_default(),
                }
            }
            EditKind::Comment => {
                self.comments.iter().find(|comment| comment.address == address).map(|comment| comment.text.to_string()).unwrap_or_default()
            }
            EditKind::Rename { address: named } => match &instruction.target {
                Some(target) if target.address == named => target.name.clone().unwrap_or_else(|| format!("sub_{named:x}")),
                _ => self
                    .code
                    .read(cx)
                    .summary()
                    .and_then(|summary| summary.name)
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| format!("sub_{named:x}")),
            },
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            let kind = this.edit.as_ref().map(|edit| edit.kind);
            match (event, kind) {
                (InputEvent::PressEnter { .. }, Some(EditKind::Patch)) => this.apply_edit(window, cx),
                (InputEvent::PressEnter { .. }, Some(_)) => this.annotate(window, cx),
                (InputEvent::Change, Some(EditKind::Patch)) => this.assemble_later(cx),
                (InputEvent::Change, Some(_)) => {
                    if let Some(edit) = this.edit.as_mut() {
                        edit.assembled = None;
                        cx.notify();
                    }
                }
                _ => {}
            }
        });
        self.edit = Some(Edit { kind, row, address, input, assembled: None, saving: false, assembling: None, _subscription: subscription });
        if kind == EditKind::Patch {
            self.assemble_later(cx);
        }
        if let Some(item) = self.item_of(address) {
            self.list.remeasure_items(item..item + 1);
        }
        cx.notify();
    }

    fn end_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.edit.take() {
            if let Some(item) = self.item_of(edit.address) {
                self.list.remeasure_items(item..item + 1);
            }
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    /// Assemble the field once typing rests.
    fn assemble_later(&mut self, cx: &mut Context<Self>) {
        let Some(binary_id) = self.session.read(cx).get(self.key).and_then(|binary| binary.binary_id.clone()) else { return };
        let Some(client) = self.session.read(cx).get(self.key).and_then(|binary| binary.client.clone()) else { return };
        let sizes: Vec<u64> = match &self.edit {
            Some(edit) => self.listing.instructions[edit.row..].iter().map(|instruction| instruction.size).collect(),
            None => return,
        };
        let Some(edit) = self.edit.as_mut() else { return };
        let text = edit.input.read(cx).value().trim().to_owned();
        let request = Assemble { binary_id, address: edit.address, text };
        let executor = cx.background_executor().clone();
        edit.assembling = Some(cx.spawn(async move |this, cx| {
            executor.timer(ASSEMBLE_DELAY).await;
            if request.text.is_empty() {
                return;
            }
            let reply = fetch::call(&client, "assemble", request.arguments(), &executor, |_| {}).await;
            let assembled = match reply.map(|reply| Assembled::parse(&reply)) {
                Ok(Assembled::Encoded { bytes, length, .. }) => match Draft::new(length, &sizes) {
                    Some(draft) => Ok((format!("{bytes}{}", "90".repeat(draft.padding() as usize)), draft.note())),
                    None => Err(SharedString::from("The function ends before the new code does.")),
                },
                Ok(Assembled::Refused { message }) => Err(message.into()),
                Err(message) => Err(message),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(edit) = this.edit.as_mut()
                    && edit.address == request.address
                    && edit.input.read(cx).value().trim() == request.text
                {
                    edit.assembled = Some(assembled);
                    cx.notify();
                }
            });
        }));
    }

    /// Enter: save the change into the patch being edited (a new one when
    /// there is none).
    fn apply_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.as_mut() else { return };
        if edit.saving || !matches!(edit.assembled, Some(Ok(_))) {
            return;
        }
        edit.saving = true;
        let op = Op::Assemble { address: edit.address, text: edit.input.read(cx).value().trim().to_owned() };
        let (key, function) = (self.key, self.function);
        let set = self.patches.update(cx, |patches, cx| {
            match patches.open_in(key, function, cx).or_else(|| patches.open().cloned().filter(|open| open.read(cx).key == key)) {
                Some(set) => Some(set),
                None => {
                    let taken: Vec<String> = patches.sets(key).iter().map(|set| set.name.clone()).collect();
                    let name = next_name(&taken.iter().map(String::as_str).collect::<Vec<_>>());
                    patches.show_set(key, name.into(), Some(function), cx)
                }
            }
        });
        let Some(set) = set else { return };
        let task = set.update(cx, |set: &mut PatchSet, cx| set.apply(op, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(()) => this.end_edit(window, cx),
                Err(message) => {
                    if let Some(edit) = this.edit.as_mut() {
                        edit.saving = false;
                        edit.assembled = Some(Err(message));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    // ---- Drawing ----

    /// The runs of instruction `row`, with the argument it sets.
    fn runs(&self, row: usize) -> Vec<(format::Run, String)> {
        let instruction = &self.listing.instructions[row];
        let instructions = &self.listing.instructions;
        let label = |address: u64| {
            let at = instructions.binary_search_by_key(&address, |row| row.address).ok()?;
            (at == 0).then(|| self.listing.extent.as_ref().and_then(|extent| extent.name.clone())).flatten()
        };
        let x64 = self.listing_x64;
        let mut runs = format::runs(
            &format::Shown {
                text: &instruction.text,
                address: instruction.address,
                size: instruction.size,
                x64,
                target: instruction.target.as_ref().map(|target| target.address),
                target_name: instruction.target.as_ref().and_then(|target| target.name.as_deref()),
            },
            &label,
        );
        if let Some((argument, _)) = self.listing.arguments.get(&row)
            && !runs.iter().any(|(run, _)| *run == format::Run::Comment)
        {
            runs.push((format::Run::Comment, format!("   ; {argument}")));
        }
        runs
    }

    fn render_item(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(item) = self.items.get(index).copied() else {
            return div().into_any_element();
        };
        let selected = self.selected(cx).and_then(|address| layout::row_at(&self.listing.instructions, address));
        let line = selected.and_then(|row| self.listing.lines.get(row).copied().flatten());
        match item {
            Item::Instruction(row) if self.edit.as_ref().is_some_and(|edit| edit.row == row) => self.render_edit(row, &t, window, cx),
            Item::Instruction(row) => self.render_row(row, selected, line, &t, cx),
            // Typing over a changed instruction: the field in its first row.
            Item::Patched { row, index, .. } if self.edit.as_ref().is_some_and(|edit| edit.row == row) => match index {
                Some(0) => self.render_edit(row, &t, window, cx),
                _ => div().into_any_element(),
            },
            Item::Patched { row, change, index } => self.render_patched(row, change, index, selected, &t, cx),
            Item::Comment { row, comment } => self.render_comment(row, comment, selected, &t),
        }
    }

    fn arrows(&self, row: usize, selected: Option<usize>, line: Option<usize>, t: &Tokens) -> Option<Canvas<()>> {
        let parts = layout::arrows_through(&self.listing.arrows, row);
        if parts.is_empty() {
            return None;
        }
        let lines = &self.listing.lines;
        let lit: Vec<bool> = parts
            .iter()
            .map(|part| {
                [part.from, part.to].iter().any(|at| Some(*at) == selected || (line.is_some() && lines.get(*at).copied().flatten() == line))
            })
            .collect();
        let (accent, muted) = (t.accent, t.line_number);
        Some(canvas(|_, _, _| {}, move |bounds, _, window, _| paint_arrows(&parts, &lit, bounds, accent, muted, window)))
    }

    /// The columns every row shares: lane, address and bytes.
    fn row_start(&self, id: ElementId, row: usize, bytes: (String, Hsla), lit: bool, t: &Tokens) -> Stateful<Div> {
        let address = self.listing.instructions[row].address;
        h_flex()
            .id(id)
            .relative()
            .w_full()
            .h(px(ROW))
            .flex_none()
            .font_family(t.mono_font.clone())
            .whitespace_nowrap()
            .child(div().flex_none().w(px(LANE)))
            .child(
                div()
                    .flex_none()
                    .w(px(ADDRESS_WIDTH))
                    .text_size(px(11.))
                    .text_color(if lit { t.syntax.address_selected } else { t.syntax.address })
                    .child(format!("{address:x}")),
            )
            .child(div().flex_none().w(px(BYTES_WIDTH)).text_size(px(11.)).text_color(bytes.1).child(bytes.0))
    }

    fn render_row(&self, row: usize, selected: Option<usize>, line: Option<usize>, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let instruction = &self.listing.instructions[row];
        let own_line = self.listing.lines.get(row).copied().flatten();
        let in_line = line.is_some() && own_line == line;
        let is_selected = selected == Some(row);
        let target = instruction.target.as_ref().map(|target| target.address);
        let mut runs = self.runs(row).into_iter();
        let mnemonic = runs.next();
        let rest: Vec<(format::Run, String)> = runs.skip_while(|(run, text)| *run == format::Run::Plain && text == " ").collect();
        self.row_start(
            ("binary-asm-row", row).into(),
            row,
            (fetch::spaced_bytes(&instruction.bytes, SHOWN_BYTES), t.line_number),
            is_selected,
            t,
        )
        .when(is_selected, |this| this.bg(with_alpha(t.accent, 0x2e)))
        .when(!is_selected && in_line, |this| this.bg(with_alpha(t.accent, 0x14)))
        .when(self.listing.starts.get(row).copied().unwrap_or(false) && row > 0, |this| this.border_t_1().border_color(t.veil(0x12)))
        .children(self.arrows(row, selected, line, t).map(|arrows| arrows.absolute().left_0().top_0().w(px(LANE)).h(px(ROW))))
        .child(
            div()
                .flex_none()
                .w(px(MNEMONIC_WIDTH))
                .text_size(px(12.5))
                .children(mnemonic.map(|(run, text)| div().text_color(format::run_color(run, t)).child(text))),
        )
        .child(h_flex().min_w_0().overflow_hidden().children(rest.into_iter().map(|(run, text)| {
            let name = run == format::Run::Name;
            div()
                .when(run == format::Run::Comment, |this| this.text_size(px(12.)))
                .when(run != format::Run::Comment, |this| this.text_size(px(12.5)))
                .text_color(format::run_color(run, t))
                .when(name && target.is_some(), |this| this.cursor_pointer().hover(|style| style.underline()))
                .child(text)
        })))
        .child(div().flex_1())
        .child(line_label(own_line, in_line, t))
        .when_some(target, |this, target| {
            this.on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, _, cx| this.follow_target(target, cx)))
        })
        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            if event.modifiers().secondary(cx)
                && let Some(target) = target
            {
                this.follow_target(target, cx);
                return;
            }
            this.click_row(row, event, window, cx)
        }))
        .into_any_element()
    }

    fn render_patched(
        &self,
        row: usize,
        change: usize,
        index: Option<usize>,
        selected: Option<usize>,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(change) = self.patched.get(change) else {
            return div().into_any_element();
        };
        let (address, bytes, text) = match index.and_then(|index| change.instructions.get(index)) {
            Some(encoded) => (encoded.address, encoded.bytes.clone(), encoded.decoded.clone()),
            None => {
                let length = change.instructions.iter().map(|encoded| encoded.bytes.len() as u64 / 2).sum::<u64>();
                (change.address + length, "90".repeat(change.padding as usize), "nop".to_owned())
            }
        };
        let runs = format::runs(
            &format::Shown { text: &text, address, size: bytes.len() as u64 / 2, x64: self.listing_x64, ..format::Shown::default() },
            &|_| None,
        );
        let mut runs = runs.into_iter();
        let mnemonic = runs.next();
        let first = index == Some(0);
        let is_selected = selected == Some(row) && first;
        h_flex()
            .id(("binary-asm-patched", row * 64 + index.map_or(63, |index| index.min(62))))
            .relative()
            .w_full()
            .h(px(ROW))
            .flex_none()
            .font_family(t.mono_font.clone())
            .whitespace_nowrap()
            .when(is_selected, |this| this.bg(with_alpha(t.accent, 0x2e)))
            .child(div().flex_none().w(px(LANE)))
            .child(
                div()
                    .flex_none()
                    .w(px(ADDRESS_WIDTH))
                    .text_size(px(11.))
                    .text_color(if is_selected { t.syntax.address_selected } else { t.syntax.address })
                    .child(format!("{address:x}")),
            )
            .child(
                div().flex_none().w(px(BYTES_WIDTH)).text_size(px(11.)).text_color(t.green).child(fetch::spaced_bytes(&bytes, SHOWN_BYTES)),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(MNEMONIC_WIDTH))
                    .text_size(px(12.5))
                    .children(mnemonic.map(|(run, text)| div().text_color(format::run_color(run, t)).child(text))),
            )
            .children(
                runs.skip_while(|(run, text)| *run == format::Run::Plain && text == " ")
                    .map(|(run, text)| div().text_size(px(12.5)).text_color(format::run_color(run, t)).child(text)),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| this.click_row(row, event, window, cx)))
            .into_any_element()
    }

    fn render_comment(&self, row: usize, comment: usize, selected: Option<usize>, t: &Tokens) -> AnyElement {
        let Some(comment) = self.comments.get(comment) else {
            return div().into_any_element();
        };
        let pending = comment.state == Some(State::Pending) && comment.agent.is_some();
        let color = if pending { t.pink } else { t.syntax.comment };
        let parts: Vec<ArrowPart> = layout::arrows_through(&self.listing.arrows, row)
            .into_iter()
            .filter(|part| !part.bottom)
            .map(|part| ArrowPart { starts: false, ends: false, top: false, bottom: false, ..part })
            .collect();
        let lit = vec![false; parts.len()];
        let (accent, muted) = (t.accent, t.line_number);
        let _ = selected;
        h_flex()
            .id(("binary-asm-comment", comment.address as usize))
            .relative()
            .w_full()
            .h(px(ROW))
            .flex_none()
            .gap(px(6.))
            .pl(px(CODE_X))
            .whitespace_nowrap()
            .when(!parts.is_empty(), |this| {
                this.child(
                    canvas(|_, _, _| {}, move |bounds, _, window, _| paint_arrows(&parts, &lit, bounds, accent, muted, window))
                        .absolute()
                        .left_0()
                        .top_0()
                        .w(px(LANE))
                        .h(px(ROW)),
                )
            })
            .when(pending, |this| this.child(Icon::new(IconName::Pencil).size(px(9.5)).text_color(color)))
            .child(div().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(color).child(format!("; {}", comment.text)))
            .when_some(comment.agent.clone().filter(|_| pending), |this, agent| {
                this.child(div().text_size(px(11.)).text_color(t.text_faint).child(format!("{agent} · waiting for you")))
            })
            .into_any_element()
    }

    /// The row being typed over, with the room for its note below.
    fn render_edit(&self, row: usize, t: &Tokens, _: &mut Window, cx: &Context<Self>) -> AnyElement {
        let Some(edit) = self.edit.as_ref() else {
            return div().into_any_element();
        };
        let instruction = &self.listing.instructions[row];
        let patch = edit.kind == EditKind::Patch;
        let bytes = match &edit.assembled {
            Some(Ok((bytes, _))) if patch => (fetch::spaced_bytes(bytes, SHOWN_BYTES), t.green),
            _ => (fetch::spaced_bytes(&instruction.bytes, SHOWN_BYTES), t.line_number),
        };
        let note = edit.assembled.as_ref().map(|assembled| {
            let (icon, color, text) = match assembled {
                Ok((_, note)) => (IconName::Check, t.green, SharedString::from(note.clone())),
                Err(message) => (IconName::X, t.red, message.clone()),
            };
            h_flex()
                .absolute()
                .left(px(CODE_X))
                .top(px(ROW + 2.))
                .gap(px(6.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(7.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.veil(0x1f))
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 0.533),
                    offset: point(px(0.), px(6.)),
                    blur_radius: px(16.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .whitespace_nowrap()
                .child(Icon::new(icon).size(px(12.)).text_color(color))
                .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(text))
        });
        v_flex()
            .id(("binary-asm-edit", row))
            .relative()
            .w_full()
            .h(px(if patch { ROW + NOTE_ROOM } else { ROW }))
            .flex_none()
            .child(
                self.row_start(("binary-asm-edit-row", row).into(), row, bytes, true, t)
                    .bg(with_alpha(t.accent, 0x29))
                    .child(
                        h_flex()
                            .flex_none()
                            .w(px(FIELD_WIDTH))
                            .h(px(ROW))
                            .px(px(6.))
                            .rounded(px(4.))
                            .bg(hsla(0., 0., 0., 0.35))
                            .border_1()
                            .border_color(t.accent)
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.5))
                            .text_color(t.text)
                            .child(Input::new(&edit.input).appearance(false).px_0().py_0().text_size(px(12.5))),
                    )
                    .child(div().flex_none().w(px(10.)))
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.ui_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(if edit.saving { "Saving…" } else { "Enter to apply · Esc" }),
                    ),
            )
            .children(note)
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .into_any_element()
    }
}

/// `line 10`, lit when its line is the selected one.
fn line_label(line: Option<usize>, lit: bool, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .w(px(LINE_WIDTH))
        .pr(px(12.))
        .justify_end()
        .font_family(t.ui_font.clone())
        .text_size(px(11.))
        .text_color(if lit { t.syntax.address_selected } else { t.line_number })
        .children(line.map(|line| format!("line {line}")))
}

/// Draw the arrows' pieces in one row's lane: the lane's vertical, the
/// stub at each end and the head where it lands. Arrows of the selected C
/// line are lit.
fn paint_arrows(parts: &[ArrowPart], lit: &[bool], bounds: Bounds<Pixels>, accent: Hsla, muted: Hsla, window: &mut Window) {
    let mid = bounds.origin.y + bounds.size.height / 2.;
    let end_x = bounds.origin.x + px(LANE - 1.);
    let width = px(1.3);
    for (part, lit) in parts.iter().zip(lit) {
        let color = if *lit { accent } else { muted };
        let x = bounds.origin.x + px(LANE_X[part.lane.min(LANE_X.len() - 1)]);
        let top = if part.top { mid } else { bounds.origin.y };
        let bottom = if part.bottom { mid } else { bounds.origin.y + bounds.size.height };
        if bottom > top {
            window
                .paint_quad(fill(Bounds::new(point(x, top), size(width, bottom - top + if part.bottom { width } else { px(0.) })), color));
        }
        if part.starts || part.ends {
            let stub_end = if part.ends { end_x - px(5.) } else { end_x };
            window.paint_quad(fill(Bounds::new(point(x, mid - width / 2.), size(stub_end - x, width)), color));
        }
        if part.ends {
            let mut head = PathBuilder::fill();
            head.move_to(point(end_x - px(6.), mid - px(3.)));
            head.line_to(point(end_x, mid));
            head.line_to(point(end_x - px(6.), mid + px(3.)));
            head.close();
            if let Ok(path) = head.build() {
                window.paint_path(path, color);
            }
        }
    }
}

impl Render for AssemblyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if let Some(state) = super::binary_state("binary-asm-state", &self.session, &t, cx) {
            return self.holding_focus(state.into_any_element());
        }
        let _ = window;
        if self.listing.instructions.is_empty() {
            let state = match &self.listing.progress {
                Some(Progress::Failed(message)) => fetch::failure(
                    "binary-asm-failed",
                    "Couldn't decode the instructions".into(),
                    message.clone(),
                    cx.listener(|this, _, _, cx| this.retry(cx)),
                    &t,
                )
                .into_any_element(),
                Some(Progress::Idle) => super::empty_state(
                    "binary-asm-state",
                    IconName::Binary,
                    "No instructions here".into(),
                    "Dove decoded nothing at this address: it may be data, or outside the file.".into(),
                    &t,
                )
                .into_any_element(),
                _ => fetch::progress("binary-asm-loading", "Decoding instructions…".into(), None, &t).into_any_element(),
            };
            return self.holding_focus(state);
        }
        let notes: Vec<String> = self.listing.note.iter().cloned().chain(self.listing.warnings.iter().cloned()).collect();
        let footer = match &self.listing.progress {
            Some(Progress::Failed(message)) => Some(
                h_flex()
                    .id("binary-asm-page-failed")
                    .flex_none()
                    .px(px(12.))
                    .py(px(6.))
                    .gap(px(10.))
                    .border_t_1()
                    .border_color(t.hairline)
                    .child(div().flex_1().text_size(px(12.)).text_color(t.danger).child(format!("The rest didn't load: {message}")))
                    .child(
                        div()
                            .id("binary-asm-retry")
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(t.link)
                            .child("Try again")
                            .on_click(cx.listener(|this, _, _, cx| this.retry(cx))),
                    )
                    .into_any_element(),
            ),
            Some(Progress::Loading) => Some(
                h_flex()
                    .flex_none()
                    .px(px(12.))
                    .py(px(4.))
                    .gap(px(8.))
                    .child(crate::kit::spinner(11., t.text_muted))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("Decoding more instructions…"))
                    .into_any_element(),
            ),
            _ if !notes.is_empty() => Some(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(4.))
                    .border_t_1()
                    .border_color(t.hairline)
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(notes.join(" · "))
                    .into_any_element(),
            ),
            _ => None,
        };
        // The viewport as laid out this frame: a held place follows it.
        let follow = self.placed.map(|placed| {
            let list = self.list.clone();
            let weak = cx.weak_entity();
            canvas(
                move |_, _, cx| {
                    let height = list.viewport_bounds().size.height;
                    if height > px(0.) && height != placed {
                        let _ = weak.update(cx, |this, cx| this.reveal_place(cx));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
        });
        v_flex()
            .id("binary-asm")
            // As the C's: the document's keys match as deep as the focus.
            .key_context("BinaryDocument BinaryAssembly")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &FollowCall, _, cx| this.follow_selected(cx)))
            .on_action(cx.listener(|this, _: &StepInto, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &StepOver, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &FindReferences, window, cx| this.references(window, cx)))
            .on_action(cx.listener(|this, _: &CopyAddress, _, cx| this.copy_address(cx)))
            .on_action(cx.listener(|this, _: &Rename, window, cx| this.rename(window, cx)))
            .on_action(cx.listener(|this, _: &Comment, window, cx| {
                if let Some(row) = this.selected_row(cx) {
                    this.begin_edit(row, EditKind::Comment, window, cx);
                }
            }))
            // A type belongs to a name of the C: Y there.
            .on_action(cx.listener(|_, _: &SetType, window, cx| window.dispatch_action(Box::new(ShowCode), cx)))
            .size_full()
            .child(
                list(self.list.clone(), cx.processor(|this, index: usize, window, cx| this.render_item(index, window, cx)))
                    .flex_1()
                    .min_h_0()
                    .w_full(),
            )
            .children(footer)
            .children(follow)
            .into_any_element()
    }
}
