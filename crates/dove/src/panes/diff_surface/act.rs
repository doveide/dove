//! Acting on a change: the bar on the change under the pointer and on the
//! one the keys are at, the same for selected lines, a file and everything
//! left, and taking back what was thrown away.
//!
//! What can be done comes from the change set ([`Act`]): keep or undo an
//! agent's lines, stage or discard the working tree's, unstage staged ones.
//! Keeping is the surface's own mark on a change (nothing is written, the
//! change stays in the diff, quieter); every other action is the change
//! set's, and the rows follow when it reads the change again.

use std::{ops::Range, rc::Rc};

use dove_diff::{Block, BlockId, Side};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    BodyKind, DiffSurface, Mark, RULER, SurfaceEvent,
    compute::FileData,
    interact::{Selection, Span},
    model::{HEADER_HEIGHT, LINE_HEIGHT, Mode},
    paint::Placed,
    parts::{count_label, counts, key_hint},
};
use crate::{
    changes::{Act, Actions, ChangeFile, FileId, Part},
    theme::{Tokens, tokens},
};

/// A glass bar: buttons 22 high inside 2 of padding and a hairline.
pub(crate) const BAR_HEIGHT: f32 = 28.;
/// From the right edge of the rows to a bar or a pill.
const BAR_INSET: f32 = 10.;
/// The room at the right of a row a bar may take: the pointer over it is
/// still on the row's change.
const BAR_REACH: f32 = 420.;
/// How far a selection's end looks for a line on a row that has none.
const LINE_REACH: usize = 256;

/// How an action reads on a button: its label, its icon and its key.
fn act_face(act: Act) -> (&'static str, IconName, &'static str) {
    match act {
        Act::Keep => ("Keep", IconName::Check, "Y"),
        Act::Undo => ("Undo", IconName::Undo2, "U"),
        Act::Stage => ("Stage", IconName::Plus, "S"),
        Act::Unstage => ("Unstage", IconName::Minus, "S"),
        Act::Discard => ("Discard", IconName::Undo2, "U"),
    }
}

/// How an action reads in a file's menu: for that file, for every file,
/// and its icon.
pub(crate) fn file_act_face(act: Act) -> (&'static str, &'static str, IconName) {
    match act {
        Act::Keep => ("Keep this file's changes", concat!("Keep every change (", crate::actions::secondary_name!(), " Y)"), IconName::Check),
        Act::Undo => ("Undo this file", "Undo every file", IconName::Undo2),
        Act::Stage => ("Stage this file", "Stage every file", IconName::Plus),
        Act::Unstage => ("Unstage this file", "Unstage every file", IconName::Minus),
        Act::Discard => ("Discard this file", "Discard every file", IconName::Undo2),
    }
}

/// The glass a bar's buttons sit on.
pub(crate) fn glass_bar(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .occlude()
        .flex_none()
        .h(px(BAR_HEIGHT))
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(t.popover_bg.opacity(0.96))
        .border_1()
        .border_color(t.glass_border)
        .shadow(vec![BoxShadow { color: t.shadow.opacity(0.5), offset: point(px(0.), px(4.)), blur_radius: px(12.), spread_radius: px(0.), inset: false }])
}

/// A button of a glass bar. `tinted`: the accepting action.
pub(crate) fn bar_button(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>, key: Option<&'static str>, tinted: bool, t: &Tokens) -> Stateful<Div> {
    let hover = if tinted { t.accent.opacity(0.24) } else { t.text.opacity(0.08) };
    h_flex()
        .id(id)
        .flex_none()
        .h(px(22.))
        .px(px(7.))
        .gap(px(6.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(tinted, |this| this.bg(t.accent.opacity(0.14)))
        .hover(move |style| style.bg(hover))
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(11.5))
        .text_color(t.text)
        .child(Icon::new(icon).size(px(12.)).text_color(if tinted { t.accent } else { t.text_secondary }))
        .child(label.into())
        .children(key.map(|key| key_hint(key, t)))
}

/// What a line selection holds that can be acted on.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Picked {
    /// Per file: its revision, the lines, and how many of them changed.
    pub parts: Vec<(FileId, u64, Part, usize)>,
    /// The changes the selection touches, per file's place.
    pub changes: Vec<(usize, Vec<BlockId>)>,
}

impl Picked {
    pub fn lines(&self) -> usize {
        self.parts.iter().map(|(.., lines)| lines).sum()
    }

    pub fn change_count(&self) -> usize {
        self.changes.iter().map(|(_, blocks)| blocks.len()).sum()
    }
}

/// The lines of both texts that rows `rows` (in `mode`'s numbering) of a
/// diff hold. Side by side a selection is of one `side` and holds lines of
/// that side alone.
pub(crate) fn rows_part(data: &FileData, mode: Mode, side: Option<Side>, rows: &Range<usize>) -> Part {
    let diff = &data.diff;
    let count = match mode {
        Mode::Unified => diff.row_count(),
        Mode::Split => diff.side_row_count(),
    };
    let rows = rows.start.min(count)..rows.end.min(count);
    if rows.is_empty() {
        return Part::default();
    }
    let lines = |row: usize| match mode {
        Mode::Unified => {
            let row = diff.row(row);
            (row.old, row.new)
        }
        Mode::Split => {
            let row = diff.side_row(row);
            (row.old, row.new)
        }
    };
    // The first line of a side at or after the first row, and one past the
    // last line of it at or before the last row.
    let range = |pick: fn((Option<usize>, Option<usize>)) -> Option<usize>, length: usize| {
        let first = (rows.start..rows.end.min(rows.start + LINE_REACH)).find_map(|row| pick(lines(row)));
        let last = (rows.start.max(rows.end.saturating_sub(LINE_REACH))..rows.end).rev().find_map(|row| pick(lines(row)));
        match (first, last) {
            (Some(first), Some(last)) => first..last + 1,
            // A stretch of rows with no line of this side at either end:
            // rows of the other side alone, when the stretch is short.
            _ if rows.len() <= LINE_REACH => 0..0,
            (Some(first), None) => first..length,
            (None, Some(last)) => 0..last + 1,
            (None, None) => 0..0,
        }
    };
    let old = if side == Some(Side::New) { 0..0 } else { range(|(old, _)| old, diff.old_lines().len()) };
    let new = if side == Some(Side::Old) { 0..0 } else { range(|(_, new)| new, diff.new_lines().len()) };
    Part { old, new }
}

/// The changes of `data` that `part` holds lines of, and how many changed
/// lines of theirs it holds.
pub(crate) fn changes_in(data: &FileData, part: &Part) -> (Vec<BlockId>, usize) {
    let blocks = data.diff.blocks();
    let within = |lines: &Range<usize>, part: &Range<usize>| lines.end.min(part.end).saturating_sub(lines.start.max(part.start));
    let first = blocks.partition_point(|block| block.old.end <= part.old.start && block.new.end <= part.new.start);
    let mut touched = Vec::new();
    let mut lines = 0;
    for block in &blocks[first..] {
        if block.old.start >= part.old.end && block.new.start >= part.new.end {
            break;
        }
        let held = within(&block.old, &part.old) + within(&block.new, &part.new);
        if held > 0 {
            touched.push(block.id);
            lines += held;
        }
    }
    (touched, lines)
}

impl DiffSurface {
    /// The rows of `block` in the mode's numbering.
    pub(crate) fn block_rows(&self, block: &Block) -> Range<usize> {
        match self.mode {
            Mode::Unified => block.rows.clone(),
            Mode::Split => block.side_rows.clone(),
        }
    }

    /// The change at a place of the viewport, when a row of one is there.
    fn change_at(&self, position: Point<Pixels>) -> Option<(FileId, BlockId)> {
        let (place, row) = self.row_at(position)?;
        let state = &self.files[place];
        let data = state.data.as_ref()?;
        let block = match self.mode {
            Mode::Unified => (row < data.diff.row_count()).then(|| data.diff.row(row).block).flatten(),
            Mode::Split => (row < data.diff.side_row_count()).then(|| data.diff.side_row(row).block).flatten(),
        }?;
        Some((state.id, data.diff.blocks()[block].id))
    }

    /// The pointer moved: the change under it gets the bar. Over the bar
    /// itself (which covers the rows) the change stays the one it is for.
    pub(crate) fn hover_change(&mut self, position: Point<Pixels>, hovered: bool, cx: &mut Context<Self>) {
        let over = if hovered {
            self.change_at(position)
        } else if self.bar_rects.iter().any(|rect| rect.contains(&position)) {
            self.hover_block
        } else {
            None
        };
        if over != self.hover_block {
            self.hover_block = over;
            self.pointer_leads = true;
            cx.notify();
        }
    }

    /// The rows moved under the pointer: what it was over is not known
    /// until it moves again.
    pub(crate) fn forget_hover(&mut self) {
        self.hover_block = None;
    }

    /// The change the keys act on: the one the pointer went to last, or the
    /// one `J` and `K` did.
    fn change_here(&self) -> Option<(FileId, BlockId)> {
        if self.pointer_leads { self.hover_block.or(self.current) } else { self.current.or(self.hover_block) }
    }

    /// What `C` comments on: the selected lines, else the line under the
    /// pointer, else the change the keys are on (its new lines, or the old
    /// ones of a change that only removes).
    pub fn comment_target(&self) -> Option<(FileId, Side, Range<usize>)> {
        if let Some(picked) = self.picked_lines() {
            return Some(picked);
        }
        if let Some((caret, _)) = self.line_under_pointer() {
            return Some((caret.file, caret.side, caret.line..caret.line + 1));
        }
        let (id, block) = self.change_here()?;
        let data = self.state(id)?.data.as_ref()?;
        let found = &data.diff.blocks()[data.diff.block_with_id(block)?];
        Some(if found.new.is_empty() { (id, Side::Old, found.old.clone()) } else { (id, Side::New, found.new.clone()) })
    }

    /// Whether a change of `file` is acted on by itself, or the file whole.
    fn offer(&self, file: &ChangeFile, cx: &App) -> (&'static [Act], bool) {
        let set = self.set.read(cx);
        let part = set.part_acts(file);
        if part.is_empty() { (set.actions().acts(), true) } else { (part, false) }
    }

    /// Tell the user when `task` fails.
    fn report(&mut self, task: Task<Result<(), SharedString>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if let Err(message) = task.await {
                let _ = this.update(cx, |_, cx| cx.emit(SurfaceEvent::Notice(message)));
            }
        })
        .detach();
    }

    /// Mark `blocks` of file `place` kept, or pending again.
    fn set_kept(&mut self, place: usize, blocks: &[BlockId], kept: bool, cx: &mut Context<Self>) {
        let marks = &mut self.files[place].marks;
        for block in blocks {
            if kept {
                marks.insert(*block, Mark::Kept);
            } else {
                marks.remove(block);
            }
        }
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// Do `act` to one change of file `id`.
    pub(crate) fn act_on_change(&mut self, id: FileId, block: BlockId, act: Act, cx: &mut Context<Self>) {
        let Some(place) = self.place(id) else {
            return;
        };
        let Some(data) = self.files[place].data.clone() else {
            return;
        };
        let Some(index) = data.diff.block_with_id(block) else {
            return;
        };
        let Some(file) = self.set.read(cx).file(id).cloned() else {
            return;
        };
        let (acts, whole_file) = self.offer(&file, cx);
        if !acts.contains(&act) {
            return;
        }
        // The keys go on to the change after this one.
        if self.current == Some((id, block)) {
            let next = data.diff.blocks().get(index + 1).or_else(|| index.checked_sub(1).and_then(|before| data.diff.blocks().get(before)));
            if let Some(next) = next.filter(|_| act != Act::Keep) {
                self.current = Some((id, next.id));
            }
        }
        match act {
            Act::Keep => self.set_kept(place, &[block], true, cx),
            _ if whole_file => self.act_on_file(id, act, cx),
            _ => {
                let found = &data.diff.blocks()[index];
                let part = Part { old: found.old.clone(), new: found.new.clone() };
                let task = self.set.update(cx, |set, cx| set.act_on_part(id, data.revision, act, part, cx));
                self.report(task, cx);
            }
        }
    }

    /// Do `act` to a whole file.
    pub(crate) fn act_on_file(&mut self, id: FileId, act: Act, cx: &mut Context<Self>) {
        if !self.set.read(cx).actions().acts().contains(&act) {
            return;
        }
        let task = match act {
            Act::Keep => {
                if let Some(place) = self.place(id) {
                    let blocks: Vec<BlockId> = self.files[place].data.as_ref().map(|data| data.diff.blocks().iter().map(|block| block.id).collect()).unwrap_or_default();
                    self.set_kept(place, &blocks, true, cx);
                }
                return;
            }
            Act::Undo => return self.undo_files(Some(id), cx),
            Act::Stage => self.set.update(cx, |set, cx| set.stage(Some(id), cx)),
            Act::Unstage => self.set.update(cx, |set, cx| set.unstage(Some(id), cx)),
            Act::Discard => self.set.update(cx, |set, cx| set.discard(Some(id), cx)),
        };
        self.report(task, cx);
    }

    /// Do `act` to every file of the change. Keeping an agent's whole
    /// change settles it: the kept files leave the pending change.
    pub(crate) fn act_on_everything(&mut self, act: Act, cx: &mut Context<Self>) {
        if !self.set.read(cx).actions().acts().contains(&act) {
            return;
        }
        let task = match act {
            Act::Undo => return self.undo_files(None, cx),
            Act::Keep => self.set.update(cx, |set, cx| set.keep(None, cx)),
            Act::Stage => self.set.update(cx, |set, cx| set.stage(None, cx)),
            Act::Unstage => self.set.update(cx, |set, cx| set.unstage(None, cx)),
            Act::Discard => self.set.update(cx, |set, cx| set.discard(None, cx)),
        };
        self.report(task, cx);
    }

    /// Undo an agent's change to one file, or to all of them, when that
    /// loses nothing: a file edited since is left for its changes to be
    /// undone one at a time.
    fn undo_files(&mut self, file: Option<FileId>, cx: &mut Context<Self>) {
        let plan = self.set.read(cx).plan_undo(file, cx);
        let set = self.set.downgrade();
        cx.spawn(async move |this, cx| {
            let outcome: Result<(), SharedString> = async {
                let plan = plan.await?;
                let name = |path: &std::path::PathBuf| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                if let Some(edited) = plan.edited_since.first() {
                    return Err(format!("{} was edited after the agent's change. Undo its changes one at a time: undoing the file would drop those edits too.", name(edited)).into());
                }
                if let Some(unknown) = plan.unrestorable.first() {
                    return Err(format!("What {} held before the change was not recorded, so it can't be put back.", name(unknown)).into());
                }
                let undo = set.update(cx, |set, cx| set.undo(file, plan, cx)).map_err(|_| SharedString::new_static("The change is no longer open."))?;
                undo.await
            }
            .await;
            if let Err(message) = outcome {
                let _ = this.update(cx, |_, cx| cx.emit(SurfaceEvent::Notice(message)));
            }
        })
        .detach();
    }

    /// What a line selection holds: per file that is acted on line by
    /// line, the lines and how many of them changed; and the changes it
    /// touches. Worked out once per selection.
    pub(crate) fn picked(&mut self, span: &Span, cx: &App) -> Rc<Picked> {
        let key = (self.selection, self.mode, self.stack_epoch, self.set.read(cx).revision());
        if let Some((cached, picked)) = &self.picked
            && *cached == key
        {
            return picked.clone();
        }
        let set = self.set.read(cx);
        let mut picked = Picked::default();
        for place in span.start.place..=span.end.place {
            let state = &self.files[place];
            let (Some(data), BodyKind::Rows) = (&state.data, state.body) else {
                continue;
            };
            let rows = state.rows(self.mode);
            let first = if place == span.start.place { span.start.row } else { 0 };
            let last = if place == span.end.place { span.end.row + 1 } else { rows };
            let part = rows_part(data, self.mode, span.side, &(first..last));
            let (changes, lines) = changes_in(data, &part);
            if changes.is_empty() {
                continue;
            }
            if set.file(state.id).is_some_and(|file| !set.part_acts(file).is_empty()) {
                picked.parts.push((state.id, data.revision, part, lines));
            }
            picked.changes.push((place, changes));
        }
        let picked = Rc::new(picked);
        self.picked = Some((key, picked.clone()));
        picked
    }

    /// Do `act` to the changed lines of the line selection.
    pub(crate) fn act_on_selection(&mut self, act: Act, cx: &mut Context<Self>) {
        let Some(span) = self.span().filter(|span| span.lines) else {
            return;
        };
        if !self.set.read(cx).actions().acts().contains(&act) {
            return;
        }
        let picked = self.picked(&span, cx);
        if act == Act::Keep {
            for (place, blocks) in &picked.changes {
                self.set_kept(*place, blocks, true, cx);
            }
            return;
        }
        for (id, revision, part, _) in picked.parts.clone() {
            let task = self.set.update(cx, |set, cx| set.act_on_part(id, revision, act, part, cx));
            self.report(task, cx);
        }
    }

    /// A key that acts on what is here: the selected lines, else the change
    /// the pointer or the keys are on. `S` stages or unstages and `U`
    /// undoes or discards, whichever the source has.
    pub fn act_here(&mut self, act: Act, cx: &mut Context<Self>) {
        let acts = self.set.read(cx).actions().acts();
        let act = match act {
            Act::Stage if acts.contains(&Act::Unstage) => Act::Unstage,
            Act::Undo if acts.contains(&Act::Discard) => Act::Discard,
            act => act,
        };
        if !acts.contains(&act) {
            return;
        }
        if self.span().is_some_and(|span| span.lines) {
            self.act_on_selection(act, cx);
        } else if let Some((id, block)) = self.change_here() {
            self.act_on_change(id, block, act, cx);
        }
    }

    /// Take Keep back from the change here.
    pub fn unkeep_here(&mut self, cx: &mut Context<Self>) {
        if let Some((id, block)) = self.change_here()
            && let Some(place) = self.place(id)
        {
            self.set_kept(place, &[block], false, cx);
        }
    }

    /// Put back the last thing a Discard or an Undo threw away.
    pub fn put_back(&mut self, cx: &mut Context<Self>) {
        let task = self.set.update(cx, |set, cx| set.put_back(cx));
        self.report(task, cx);
    }

    /// Whether a change's actions sit in a row of their own above it (a
    /// compact diff, too narrow for a bar over the code) rather than in a
    /// bar over its first row.
    pub(crate) fn has_strips(&self, cx: &App) -> bool {
        self.geometry.compact && (self.set.read(cx).actions() != Actions::None || self.host.is_some())
    }

    /// The bars of this frame: on the change under the pointer and on the
    /// one the keys are at, and the Kept pills of the kept changes on
    /// screen. A diff with strips has neither: they say it all.
    pub(crate) fn change_bars(&mut self, cx: &mut Context<Self>) -> Vec<Placed> {
        let t = tokens(cx);
        let mut placed = Vec::new();
        self.bar_rects.clear();
        let actions = self.set.read(cx).actions();
        if actions == Actions::None || self.has_strips(cx) {
            return placed;
        }
        let targets: Vec<(FileId, BlockId)> = self.hover_block.into_iter().chain(self.current.filter(|current| Some(*current) != self.hover_block)).collect();
        // While lines are picked the selection's bar speaks for them.
        if !self.span().is_some_and(|span| span.lines) {
            for (id, block) in &targets {
                if let Some(bar) = self.change_bar(*id, *block, &t, cx) {
                    let left = (bar.x + bar.width - BAR_REACH).max(bar.x);
                    self.bar_rects.push(Bounds::new(point(px(left), px(bar.y)), size(px(bar.x + bar.width - left), px(bar.height))));
                    placed.push(bar);
                }
            }
        }
        if actions != Actions::KeepUndo {
            return placed;
        }
        let (x, width) = self.bar_room();
        for row in self.shown.iter() {
            let state = &self.files[row.place];
            if state.marks.is_empty() {
                continue;
            }
            let Some(data) = &state.data else {
                continue;
            };
            let block = match self.mode {
                Mode::Unified => (row.row < data.diff.row_count()).then(|| data.diff.row(row.row).block).flatten(),
                Mode::Split => (row.row < data.diff.side_row_count()).then(|| data.diff.side_row(row.row).block).flatten(),
            };
            let Some(block) = block.map(|block| &data.diff.blocks()[block]) else {
                continue;
            };
            if self.block_rows(block).start != row.row || state.marks.get(&block.id) != Some(&Mark::Kept) || targets.contains(&(state.id, block.id)) {
                continue;
            }
            let pill = h_flex()
                .flex_none()
                .h(px(18.))
                .px(px(7.))
                .gap(px(4.))
                .rounded(px(9.))
                .bg(t.status_done.opacity(0.13))
                .font_weight(FontWeight::MEDIUM)
                .text_size(px(11.))
                .text_color(t.text_secondary)
                .child(Icon::new(IconName::Check).size(px(11.)).text_color(t.status_done))
                .child("Kept");
            let element = h_flex().size_full().justify_end().pr(px(BAR_INSET)).child(pill).into_any_element();
            placed.push(Placed { element, x, y: row.y, width, height: LINE_HEIGHT, moving: row.moving });
        }
        placed
    }

    /// Where bars and pills go: the right edge of the rows, or of the old
    /// half side by side.
    fn bar_room(&self) -> (f32, f32) {
        match self.mode {
            Mode::Unified => (0., self.geometry.width - RULER),
            Mode::Split => (self.geometry.cell_x(Side::Old), self.geometry.cell_width(Side::Old)),
        }
    }

    /// The bar on one change: what the source can do to it.
    fn change_bar(&self, id: FileId, block: BlockId, t: &Tokens, cx: &mut Context<Self>) -> Option<Placed> {
        let place = self.place(id)?;
        let state = &self.files[place];
        if state.body != BodyKind::Rows {
            return None;
        }
        let data = state.data.as_ref()?;
        let index = data.diff.block_with_id(block)?;
        let rows = self.block_rows(&data.diff.blocks()[index]);
        let wrapped = state.wrapped.as_deref();
        let top = self.file_top(place) - self.scroll_top();
        let first = (top + state.sheet.row_top(rows.start, wrapped)?) as f32;
        let last = (top + state.sheet.row_top(rows.end.saturating_sub(1), wrapped)?) as f32;
        // On its first row, or under the pinned header while that row is
        // above it.
        if last + LINE_HEIGHT <= HEADER_HEIGHT || first >= self.geometry.height {
            return None;
        }
        let y = first.max(HEADER_HEIGHT).min(last) - (BAR_HEIGHT - LINE_HEIGHT) / 2.;
        let buttons = self.change_buttons(place, index, t, cx);
        if buttons.is_empty() {
            return None;
        }
        let bar = glass_bar(("diff-change-bar", state.serial * 65_536 + index as u64), t).children(buttons);
        let (x, width) = self.bar_room();
        let element = h_flex().size_full().justify_end().pr(px(BAR_INSET)).child(bar).into_any_element();
        Some(Placed { element, x, y, width, height: BAR_HEIGHT, moving: false })
    }

    /// The row of actions above the change that starts at `row` of file
    /// `place` (a compact diff's): what it adds and removes, and what the
    /// source can do to it.
    pub(crate) fn change_strip(&self, place: usize, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let found = self.files[place].data.as_ref().and_then(|data| {
            let index = (row < data.diff.row_count()).then(|| data.diff.row(row).block).flatten()?;
            let block = &data.diff.blocks()[index];
            Some((index, block.old.len(), block.new.len()))
        });
        let Some((index, removed, added)) = found else {
            return div().into_any_element();
        };
        h_flex()
            .size_full()
            .block_mouse_except_scroll()
            .pl(px(self.geometry.code))
            .pr(px(BAR_INSET))
            .gap(px(2.))
            .bg(t.text.opacity(0.025))
            .child(counts(added, removed, 11., &t).flex_1())
            .children(self.change_buttons(place, index, &t, cx))
            .into_any_element()
    }

    /// What the source can do to change `index` of file `place`: Keep (or
    /// Kept and Unkeep), Undo or Discard, and Comment when there is a host.
    fn change_buttons(&self, place: usize, index: usize, t: &Tokens, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let state = &self.files[place];
        let Some(data) = state.data.as_ref() else {
            return Vec::new();
        };
        let (id, block) = (state.id, data.diff.blocks()[index].id);
        let Some(file) = self.set.read(cx).file(id).cloned() else {
            return Vec::new();
        };
        let (acts, whole_file) = self.offer(&file, cx);
        let kept = state.marks.get(&block) == Some(&Mark::Kept);
        let key = state.serial * 65_536 + index as u64;
        let mut buttons = Vec::new();
        for (order, &act) in acts.iter().enumerate() {
            let (label, icon, hint) = act_face(act);
            if act == Act::Keep && kept {
                buttons.push(
                    h_flex()
                        .id(("diff-change-kept", key))
                        .flex_none()
                        .h(px(22.))
                        .px(px(7.))
                        .gap(px(5.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(Icon::new(IconName::Check).size(px(12.)).text_color(t.status_done))
                        .child("Kept"),
                );
                buttons.push(bar_button(("diff-change-unkeep", key), IconName::RotateCcw, "Unkeep", Some("Shift Y"), false, t).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(place) = this.place(id) {
                        this.set_kept(place, &[block], false, cx);
                    }
                })));
                continue;
            }
            // A file that is acted on whole says so; keeping is always the
            // change's own mark.
            let label: SharedString = if whole_file && act != Act::Keep { format!("{label} file").into() } else { label.into() };
            let name = match order {
                0 => "diff-change-first",
                _ => "diff-change-second",
            };
            buttons.push(bar_button((name, key), icon, label, Some(hint), order == 0, t).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.act_on_change(id, block, act, cx);
            })));
        }
        // A comment on the change: on its new lines, or on the old ones of
        // a change that only removes.
        if self.host.is_some() {
            let found = &data.diff.blocks()[index];
            let (side, lines) = if found.new.is_empty() { (Side::Old, found.old.clone()) } else { (Side::New, found.new.clone()) };
            buttons.push(bar_button(("diff-change-comment", key), IconName::MessageSquarePlus, "Comment", Some("C"), false, t).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.emit(SurfaceEvent::Comment { file: id, side, lines: lines.clone() });
            })));
        }
        buttons
    }

    /// What a line selection's bar offers besides Copy: the source's
    /// actions on the changed lines it holds.
    pub(crate) fn selection_acts(&mut self, span: &Span, t: &Tokens, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let acts = self.set.read(cx).actions().acts();
        if acts.is_empty() {
            return Vec::new();
        }
        let picked = self.picked(span, cx);
        let (lines, changes) = (picked.lines(), picked.change_count());
        acts.iter()
            .enumerate()
            .filter_map(|(order, &act)| {
                let (verb, icon, hint) = act_face(act);
                // Keeping marks whole changes; the rest is line by line.
                let label = match (act, lines, changes) {
                    (Act::Keep, _, 0) | (Act::Undo | Act::Stage | Act::Unstage | Act::Discard, 0, _) => return None,
                    (Act::Keep, _, 1) => "Keep 1 change".to_string(),
                    (Act::Keep, _, changes) => format!("Keep {} changes", count_label(changes)),
                    (_, 1, _) => format!("{verb} 1 line"),
                    (_, lines, _) => format!("{verb} {} lines", count_label(lines)),
                };
                let name = match order {
                    0 => "diff-selection-first",
                    _ => "diff-selection-second",
                };
                Some(bar_button(name, icon, label, Some(hint), order == 0, t).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.act_on_selection(act, cx);
                })))
            })
            .collect()
    }

    /// The pill that offers to put back what was last thrown away.
    pub(crate) fn discarded_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let discarded = self.set.read(cx).discarded()?;
        let label = format!("{} {}", if discarded.undone { "Undid" } else { "Discarded" }, discarded.what);
        let hover = t.text.opacity(0.08);
        let set = self.set.clone();
        Some(
            h_flex()
                .absolute()
                .bottom(px(if self.news > 0 { 48. } else { 14. }))
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    glass_bar("diff-discarded", &t)
                        .child(Icon::new(IconName::Undo2).size(px(12.)).text_color(t.text_muted).ml(px(7.)))
                        .child(div().max_w(px(360.)).truncate().px(px(4.)).text_size(px(11.5)).text_color(t.text_secondary).child(label))
                        .child(
                            bar_button("diff-put-back", IconName::RotateCcw, "Put back", Some("Shift U"), true, &t)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.put_back(cx))),
                        )
                        .child(
                            div()
                                .id("diff-discarded-forget")
                                .flex_none()
                                .size(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted))
                                .tooltip(|window, cx| Tooltip::new("Don't offer this again").build(window, cx))
                                .on_click(move |_, _, cx| set.update(cx, |set, cx| set.forget_discarded(cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// What the cache of a selection's [`Picked`] goes by.
pub(crate) type PickedKey = (Option<Selection>, Mode, u64, u64);

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// Old lines 0..6, with line 1 changed, line 3 removed and two lines
    /// added after line 4.
    fn data() -> FileData {
        let old = "a\nb\nc\nd\ne\nf\n";
        let new = "a\nB\nc\ne\nx\ny\nf\n";
        FileData::new(1, old.into(), new.into(), false)
    }

    #[test]
    fn rows_name_the_lines_of_both_texts_they_hold() {
        let data = data();
        // Unified rows: a, -b, +B, c, -d, e, +x, +y, f.
        assert_eq!(data.diff.row_count(), 9);
        let part = |rows: Range<usize>| rows_part(&data, Mode::Unified, None, &rows);
        assert_eq!(part(0..9), Part { old: 0..6, new: 0..7 });
        // The removed row alone, the added row alone, and both.
        assert_eq!(part(1..2), Part { old: 1..2, new: 0..0 });
        assert_eq!(part(2..3), Part { old: 0..0, new: 1..2 });
        assert_eq!(part(1..3), Part { old: 1..2, new: 1..2 });
        // From an unchanged line into the lines added after it.
        assert_eq!(part(5..7), Part { old: 4..5, new: 3..5 });
        assert_eq!(part(3..3), Part::default());
        // Side by side a selection is of one side: its lines alone.
        let rows = data.diff.side_row_count();
        assert_eq!(rows_part(&data, Mode::Split, Some(Side::New), &(0..rows)), Part { old: 0..0, new: 0..7 });
        assert_eq!(rows_part(&data, Mode::Split, Some(Side::Old), &(0..rows)), Part { old: 0..6, new: 0..0 });
    }

    #[test]
    fn a_selection_counts_the_changed_lines_and_the_changes_it_touches() {
        let data = data();
        let blocks = data.diff.blocks();
        assert_eq!(blocks.len(), 3);
        // Everything: b for B, d gone, x and y added.
        let (touched, lines) = changes_in(&data, &Part { old: 0..6, new: 0..7 });
        assert_eq!((touched.len(), lines), (3, 5));
        // Unchanged lines alone hold nothing.
        assert_eq!(changes_in(&data, &Part { old: 2..3, new: 2..3 }), (Vec::new(), 0));
        // One of the two added lines: one line of the last change.
        let (touched, lines) = changes_in(&data, &Part { old: 0..0, new: 5..6 });
        assert_eq!((touched, lines), (vec![blocks[2].id], 1));
        // The removed line by its old place alone.
        let (touched, lines) = changes_in(&data, &Part { old: 3..4, new: 0..0 });
        assert_eq!((touched, lines), (vec![blocks[1].id], 1));
    }
}
