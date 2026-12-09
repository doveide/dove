//! Asking a language server about names in the diff: the editor's hover
//! card over a name on the new side, and go to definition.
//!
//! The diff draws its own text, so there is no editor to ask through. A
//! file whose names are looked at is held open at its server by position
//! (`lsp::hold`), the first time a name in it is asked about and only while
//! the new side is the file as it is on disk: a position in any other text
//! would mean something else to the server, and its findings about that
//! text would be filed under the real file. A few files are held at a time;
//! a file is let go when it leaves the change or is read again.
//!
//! The pointer resting on a name, or moving inside it, asks once and draws
//! nothing: the question goes out when the name under the pointer changes.

use std::{collections::HashMap, ops::Range, path::PathBuf, rc::Rc, time::Duration};

use dove_diff::Side;
use gpui_kit::component::input::{HoverPopoverState, Rope, RopeExt as _};
use gpui_kit::*;

use super::{
    DiffSurface, SurfaceEvent,
    interact::Caret,
    model::{LINE_HEIGHT, Mode, display_offset},
    paint::Tone,
};
use crate::{
    changes::FileId,
    chrome::hover_card::{HoverCard, HoverCardEvent, key_moves_on},
    lsp::{self, LspDocument},
    panes::language_for,
    workspace::Workspace,
};

/// How long the pointer rests on a name before it is asked about.
const HOVER_DELAY: Duration = Duration::from_millis(150);
/// Files held open at their servers at a time.
const HELD_FILES: usize = 6;

const NOT_ON_DISK: &str = "This side is not the file as it is on disk now, so the language server cannot be asked about it.";
const NO_SERVER: &str = "No language server covers this kind of file.";
const NOT_RUNNING: &str = "The language server for this file is not running yet. Try again in a moment.";
const EDITED: &str = "This file has changes in an editor that are not saved yet, so the language server has other text than this.";
const REMOVED: &str = "This line was removed, so it has no place in the file now. Go to definition works on the new side.";
const NO_NAME: &str = "Put the pointer or the cursor on a name on the new side first.";
const NO_DEFINITION: &str = "No definition was found for this name.";

/// What a host gives the surface so that names can be looked up.
#[derive(Clone)]
pub struct Lookups {
    /// The project folder: the language server's workspace.
    pub root: PathBuf,
    pub workspace: WeakEntity<Workspace>,
}

/// A name on the new side of a file: its line and its bytes there.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Name {
    file: FileId,
    line: usize,
    range: Range<usize>,
}

/// A file as the language server has it.
enum Held {
    /// Being compared with the file on disk.
    Checking,
    Ready {
        doc: Rc<LspDocument>,
        rope: Rope,
        card: Entity<HoverCard>,
        _events: Subscription,
    },
    /// Why its names cannot be looked up.
    Unavailable(&'static str),
}

struct HeldFile {
    /// The revision of the file its text is of.
    revision: u64,
    held: Held,
    /// When it was last asked about.
    used: u64,
    _check: Option<Task<()>>,
}

/// What was asked of a file that was still being checked.
enum Pending {
    Hover(Name),
    Definition(Caret),
}

/// The surface's dealings with language servers.
#[derive(Default)]
pub(crate) struct Lookup {
    host: Option<Lookups>,
    files: HashMap<FileId, HeldFile>,
    /// The name under the pointer, asked about once.
    target: Option<Name>,
    asking: Option<Task<()>>,
    going: Option<Task<()>>,
    /// The name the open card is about.
    shown: Option<Name>,
    pending: Option<Pending>,
    uses: u64,
    /// Hears every key, see [`Lookup::give_up_hover`].
    _keys: Option<Subscription>,
}

impl Lookup {
    /// The project folder and workspace names are looked up through: an
    /// editor inside the diff attaches to its language server with them.
    pub fn host(&self) -> Option<&Lookups> {
        self.host.as_ref()
    }

    /// The name the hover card is about in file `id`, for the painter.
    pub fn shown_in(&self, id: FileId) -> Option<(Side, usize, Range<usize>)> {
        self.shown.as_ref().filter(|name| name.file == id).map(|name| (Side::New, name.line, name.range.clone()))
    }

    /// The card that is open.
    pub fn card(&self) -> Option<Entity<HoverCard>> {
        match &self.files.get(&self.shown.as_ref()?.file)?.held {
            Held::Ready { card, .. } => Some(card.clone()),
            _ => None,
        }
    }

    /// Let go of the files that are no longer part of the change.
    pub fn keep_files(&mut self, mut is_there: impl FnMut(FileId) -> bool) {
        self.files.retain(|id, _| is_there(*id));
        if self.shown.as_ref().is_some_and(|name| !self.files.contains_key(&name.file)) {
            self.shown = None;
        }
    }

    /// Forget the name the pointer is on and what was asked about it and
    /// has not come yet: the wait, the file being opened at its server,
    /// the server's answer. No card comes of it.
    fn give_up_hover(&mut self) {
        self.asking = None;
        self.target = None;
        if matches!(self.pending, Some(Pending::Hover(_))) {
            self.pending = None;
        }
    }

    /// Let go of file `id`: it was read again.
    pub fn forget(&mut self, id: FileId) {
        self.files.remove(&id);
        if self.shown.as_ref().is_some_and(|name| name.file == id) {
            self.shown = None;
        }
        if self.target.as_ref().is_some_and(|name| name.file == id) {
            self.target = None;
            self.asking = None;
        }
    }
}

/// What is known of a held file right now.
enum Now {
    Checking,
    Ready(Rc<LspDocument>, Rope),
    Unavailable(&'static str),
}

impl DiffSurface {
    /// Let names be looked up through the project's language servers (or
    /// stop, with `None`).
    pub fn set_lookups(&mut self, lookups: Option<Lookups>, cx: &mut Context<Self>) {
        self.close_card(cx);
        // A key gives up the hover the pane is waiting for, as it closes a
        // card that is up (the card sees to that itself): none arrives
        // after the key, over what the key was for.
        let keys = lookups.is_some().then(|| {
            let surface = cx.weak_entity();
            cx.intercept_keystrokes(move |event, _, cx| {
                if key_moves_on(&event.keystroke) {
                    let _ = surface.update(cx, |this, _| {
                        if this.lookup.shown.is_none() {
                            this.lookup.give_up_hover();
                        }
                    });
                }
            })
        });
        self.lookup = Lookup { host: lookups, _keys: keys, ..Lookup::default() };
    }

    /// The pointer is at `position` of the viewport (or off the rows): ask
    /// about the name there once it has rested on it.
    pub(crate) fn look_up(&mut self, position: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        if self.lookup.host.is_none() {
            return;
        }
        let name = position
            .and_then(|position| self.name_at(position))
            .filter(|(caret, _)| caret.side == Side::New)
            .map(|(caret, range)| Name { file: caret.file, line: caret.line, range });
        if name == self.lookup.target {
            return;
        }
        self.lookup.target = name.clone();
        self.lookup.asking = None;
        let Some(name) = name else {
            return;
        };
        // From one name to the next while the card is up there is no wait.
        let wait = self.lookup.shown.is_none();
        self.lookup.asking = Some(cx.spawn_in(window, async move |this, cx| {
            if wait {
                cx.background_executor().timer(HOVER_DELAY).await;
            }
            let _ = this.update_in(cx, |this, window, cx| this.ask_hover(name, window, cx));
        }));
    }

    /// Hold file `id` open at its language server, for the revision it is
    /// shown at, and say where that stands.
    fn hold(&mut self, id: FileId, window: &mut Window, cx: &mut Context<Self>) -> Now {
        let Some(data) = self.state(id).and_then(|state| state.data.clone()) else {
            return Now::Unavailable(NOT_ON_DISK);
        };
        self.lookup.uses += 1;
        let used = self.lookup.uses;
        if let Some(file) = self.lookup.files.get_mut(&id).filter(|file| file.revision == data.revision) {
            file.used = used;
            return match &file.held {
                Held::Checking => Now::Checking,
                Held::Ready { doc, rope, .. } => Now::Ready(doc.clone(), rope.clone()),
                Held::Unavailable(why) => Now::Unavailable(why),
            };
        }
        let Some(path) = self.set.read(cx).file(id).and_then(|file| file.new_path.clone()) else {
            return Now::Unavailable(REMOVED);
        };
        // The file asked about longest ago makes room.
        if self.lookup.files.len() >= HELD_FILES {
            let open = self.lookup.shown.as_ref().map(|name| name.file);
            if let Some(oldest) =
                self.lookup.files.iter().filter(|(file, _)| Some(**file) != open).min_by_key(|(_, held)| held.used).map(|(file, _)| *file)
            {
                self.lookup.files.remove(&oldest);
            }
        }
        let revision = data.revision;
        let read = cx.background_executor().spawn({
            let path = path.clone();
            async move { std::fs::read(&path).is_ok_and(|bytes| bytes == data.new.as_bytes()).then(|| Rope::from(&*data.new)) }
        });
        let check = cx.spawn_in(window, async move |this, cx| {
            let rope = read.await;
            let _ = this.update_in(cx, |this, window, cx| this.held_checked(id, revision, path, rope, window, cx));
        });
        self.lookup.files.insert(id, HeldFile { revision, held: Held::Checking, used, _check: Some(check) });
        Now::Checking
    }

    /// The new side of file `id` was compared with the file on disk: `rope`
    /// is its text when the two are the same.
    fn held_checked(&mut self, id: FileId, revision: u64, path: PathBuf, rope: Option<Rope>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.lookup.host.clone() else {
            return;
        };
        if !self.lookup.files.get(&id).is_some_and(|file| file.revision == revision) {
            return;
        }
        let held = match rope {
            None => Held::Unavailable(NOT_ON_DISK),
            Some(rope) => match lsp::hold(&path, &host.root, rope.clone(), cx) {
                None => Held::Unavailable(NO_SERVER),
                Some(doc) => {
                    let doc = Rc::new(doc);
                    let place =
                        self.set.read(cx).file(id).map_or_else(|| path.to_string_lossy().into_owned(), |file| file.display.to_string());
                    let card = cx.new(|cx| {
                        HoverCard::placed(place, language_for(&path), rope.clone(), Some(doc.clone()), host.workspace.clone(), window, cx)
                    });
                    let events = cx.subscribe_in(&card, window, move |this, _, event: &HoverCardEvent, window, cx| match event {
                        HoverCardEvent::Dismissed => {
                            this.lookup.shown = None;
                            this.lookup.target = None;
                            cx.notify();
                        }
                        HoverCardEvent::GoToDefinition(offset) => this.go_to_definition_from(id, *offset, window, cx),
                        HoverCardEvent::FindReferences(_) | HoverCardEvent::FixWithAi { .. } | HoverCardEvent::Explain { .. } => {}
                    });
                    Held::Ready { doc, rope, card, _events: events }
                }
            },
        };
        if let Some(file) = self.lookup.files.get_mut(&id) {
            file.held = held;
            file._check = None;
        }
        match self.lookup.pending.take() {
            Some(Pending::Hover(name)) if name.file == id => self.ask_hover(name, window, cx),
            Some(Pending::Definition(caret)) if caret.file == id => self.go_to_definition_at(caret, window, cx),
            other => self.lookup.pending = other,
        }
    }

    /// The byte of the new text where `line` of file `id` starts.
    fn line_start(&self, id: FileId, line: usize) -> Option<usize> {
        let data = self.state(id)?.data.as_ref()?;
        (line < data.diff.new_lines().len()).then(|| data.diff.new_lines().range(line).start)
    }

    /// Ask the server about `name`, which the pointer is still on.
    fn ask_hover(&mut self, name: Name, window: &mut Window, cx: &mut Context<Self>) {
        if self.lookup.target.as_ref() != Some(&name) {
            return;
        }
        let (doc, rope) = match self.hold(name.file, window, cx) {
            Now::Ready(doc, rope) => (doc, rope),
            Now::Checking => {
                self.lookup.pending = Some(Pending::Hover(name));
                return;
            }
            Now::Unavailable(_) => return,
        };
        let Some(start) = self.line_start(name.file, name.line) else {
            return;
        };
        if !doc.has_text(&rope, cx) {
            return;
        }
        let request = doc.hover(&rope, start + name.range.start, window, cx);
        self.lookup.asking = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(hover)) = request.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| this.show_hover(name, hover, window, cx));
        }));
    }

    /// The server answered about `name`: hang the card under it.
    fn show_hover(&mut self, name: Name, hover: dove_lsp::lsp_types::Hover, window: &mut Window, cx: &mut Context<Self>) {
        if self.lookup.target.as_ref() != Some(&name) {
            return;
        }
        let Some(HeldFile { held: Held::Ready { rope, card, .. }, .. }) = self.lookup.files.get(&name.file) else {
            return;
        };
        let (Some(start), Some(line_len)) = (
            self.line_start(name.file, name.line),
            self.state(name.file).and_then(|state| state.data.as_ref()).map(|data| data.line(Side::New, name.line).len()),
        ) else {
            return;
        };
        // What the server says the name is, when that is on this line.
        let said = hover.range.map(|range| rope.position_to_offset(&range.start)..rope.position_to_offset(&range.end));
        let symbol = said
            .filter(|range| range.start >= start && range.end <= start + line_len && range.start < range.end)
            .unwrap_or(start + name.range.start..start + name.range.end);
        let shown = Name { range: symbol.start - start..symbol.end - start, ..name };
        let Some(bounds) = self.name_bounds(&shown) else {
            return;
        };
        card.clone().update(cx, |card, cx| card.show(HoverPopoverState { symbol_range: symbol, hover }, bounds, window, cx));
        self.lookup.shown = Some(shown);
        cx.notify();
    }

    /// Where `name` is drawn, in the window.
    fn name_bounds(&self, name: &Name) -> Option<Bounds<Pixels>> {
        let place = self.place(name.file)?;
        let data = self.files[place].data.as_ref()?;
        let row = self.row_of(data, Side::New, name.line);
        let shown = self.shown.iter().find(|shown| shown.place == place && shown.row == row)?;
        let cell =
            shown.cells.iter().flatten().find(|cell| cell.side == Side::New && cell.line == name.line && cell.tone != Tone::Filler)?;
        let source = data.line(Side::New, name.line);
        let range = display_offset(source, name.range.start)..display_offset(source, name.range.end);
        let (display_row, x, width) = cell.shape.as_ref()?.spans(&range).next()?;
        let cell_x = if self.mode == Mode::Split { self.geometry.cell_x(Side::New) } else { 0. };
        let left = cell_x + self.geometry.code - self.scroll_x + x;
        Some(Bounds::new(self.origin + point(px(left), px(shown.y + display_row as f32 * LINE_HEIGHT)), size(px(width), px(LINE_HEIGHT))))
    }

    /// Take the hover card down and forget what the pointer was on: the
    /// rows moved, or something else has the pointer's attention.
    pub(crate) fn close_card(&mut self, cx: &mut Context<Self>) {
        self.lookup.give_up_hover();
        if let Some(card) = self.lookup.card() {
            card.update(cx, |card, cx| card.hide(cx));
        }
        if self.lookup.shown.take().is_some() {
            cx.notify();
        }
    }

    /// F12: go to the definition of the name under the pointer, else of the
    /// one the selection ends in.
    pub fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pointed = self.pointer.and_then(|pointer| self.name_at(pointer)).map(|(caret, _)| caret);
        match pointed.or(self.selection.map(|selection| selection.head)) {
            Some(caret) => self.go_to_definition_at(caret, window, cx),
            None => cx.emit(SurfaceEvent::Notice(NO_NAME.into())),
        }
    }

    /// Go to the definition of the name at `caret`.
    pub(crate) fn go_to_definition_at(&mut self, caret: Caret, window: &mut Window, cx: &mut Context<Self>) {
        self.close_card(cx);
        if self.lookup.host.is_none() {
            return;
        }
        // The old half of an unchanged row is the same line as its new half.
        let caret = match caret.side {
            Side::New => Some(caret),
            Side::Old => self.state(caret.file).and_then(|state| state.data.as_ref()).and_then(|data| {
                let row = data.diff.row(data.diff.row_of(Side::Old, caret.line));
                (row.kind == dove_diff::RowKind::Context && !row.ignored).then_some(row.new).flatten().map(|line| Caret {
                    side: Side::New,
                    line,
                    ..caret
                })
            }),
        };
        let Some(caret) = caret else {
            cx.emit(SurfaceEvent::Notice(REMOVED.into()));
            return;
        };
        let (doc, rope) = match self.hold(caret.file, window, cx) {
            Now::Ready(doc, rope) => (doc, rope),
            Now::Checking => {
                self.lookup.pending = Some(Pending::Definition(caret));
                return;
            }
            Now::Unavailable(why) => {
                cx.emit(SurfaceEvent::Notice(why.into()));
                return;
            }
        };
        match self.line_start(caret.file, caret.line) {
            Some(start) => self.go_to_definition_in(&doc, &rope, start + caret.offset, window, cx),
            None => cx.emit(SurfaceEvent::Notice(REMOVED.into())),
        }
    }

    /// The hover card of file `id` asks for the definition of the name at
    /// byte `offset` of its text.
    fn go_to_definition_from(&mut self, id: FileId, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Now::Ready(doc, rope) = self.hold(id, window, cx) {
            self.go_to_definition_in(&doc, &rope, offset, window, cx);
        }
    }

    fn go_to_definition_in(&mut self, doc: &Rc<LspDocument>, rope: &Rope, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !doc.has_text(rope, cx) {
            let why = if doc.status_label(cx).is_none() { NOT_RUNNING } else { EDITED };
            cx.emit(SurfaceEvent::Notice(why.into()));
            return;
        }
        let request = doc.definitions(rope, offset, window, cx);
        self.lookup.going = Some(cx.spawn(async move |this, cx| {
            let found = request.await;
            let _ = this.update(cx, |_, cx| {
                let place = found
                    .as_ref()
                    .ok()
                    .and_then(|links| links.first())
                    .and_then(|link| Some((dove_lsp::uri_to_path(&link.target_uri)?, link.target_selection_range.start)));
                cx.emit(match (place, found) {
                    (Some((path, start)), _) => SurfaceEvent::Open { path, line: start.line + 1, column: start.character + 1 },
                    (None, Ok(_)) => SurfaceEvent::Notice(NO_DEFINITION.into()),
                    (None, Err(err)) => SurfaceEvent::Notice(format!("The language server could not answer: {err:#}").into()),
                });
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn giving_up_a_hover_drops_what_was_asked_and_not_a_definition_on_its_way() {
        let name = Name { file: FileId::for_test(1), line: 27, range: 4..14 };
        // The pointer rests on a name of a file no card exists for yet:
        // the wait runs, then the file is opened at its server.
        let mut lookup = Lookup {
            target: Some(name.clone()),
            asking: Some(Task::ready(())),
            pending: Some(Pending::Hover(name.clone())),
            ..Lookup::default()
        };
        lookup.give_up_hover();
        assert!(lookup.target.is_none() && lookup.asking.is_none() && lookup.pending.is_none());

        // F12 asked for a definition in a file that is being opened: that
        // is not a hover, and still goes there.
        let caret = Caret { file: FileId::for_test(1), side: Side::New, line: 27, offset: 6 };
        let mut lookup =
            Lookup { target: Some(name), asking: Some(Task::ready(())), pending: Some(Pending::Definition(caret)), ..Lookup::default() };
        lookup.give_up_hover();
        assert!(lookup.target.is_none() && lookup.asking.is_none());
        assert!(matches!(lookup.pending, Some(Pending::Definition(_))));
    }
}
