//! Editing a file inside the diff.
//!
//! A file whose new side is the file on disk can be changed where it is
//! read: its rows give way to the code editor on that file, as tall as the
//! file and in the same scroll, so nothing around it moves and the surface
//! keeps scrolling everything (the editor lays out only the rows the
//! viewport shows, see `dove patch (clipped rows)` in `vendor/README.md`).
//! One file at a time.
//!
//! The text is written to the file a moment after the last key, on Ctrl+S
//! and when edit mode ends; a write goes through only while the file still
//! holds what was last read or written here, so an agent's edit or another
//! program's is never overwritten without being asked for (Ctrl+S does
//! ask for it). When edit mode ends the change set is told and the file's
//! rows come back as the diff of what was written, against the same old
//! side. The editor attaches to the file's language server like a file
//! pane's does, taking the file over from the diff's own hold on it.

use std::{path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use dove_diff::{Diff, DiffOptions};
use gpui_kit::component::input::{
    Editor, EditorState, GutterDecoration, GutterDecorationCollection, InputEvent, Rope, RopeExt as _, TabSize,
};
use gpui_kit::component::{Sizable as _, h_flex};
use gpui_kit::*;

use super::{
    BodyKind, DiffSurface, LANE, LaneCell, Loaded, SurfaceEvent,
    compute::FileData,
    model::{self, HEADER_HEIGHT, LINE_HEIGHT},
};
use crate::{
    changes::{FileId, edits::same_text},
    chrome::hover_card::{HoverCard, HoverCardRequest},
    lsp::{self, LspDocument},
    panes::language_for,
    theme::tokens,
};

/// Key context of the editor inside the diff: the surface's single keys
/// type there.
pub(crate) const EDIT_CONTEXT: &str = "DoveChangesEdit";
/// Clear space under the editor's last line, so its text never has to
/// scroll inside it.
const EDIT_PAD: f32 = 8.;
/// How long after the last key the file is written.
const SAVE_PAUSE: Duration = Duration::from_millis(700);
/// How long after the last key the change marks are worked out again.
const MARKS_PAUSE: Duration = Duration::from_millis(150);
/// Lines kept between the caret and the edge of the viewport.
const CARET_MARGIN: f32 = 2. * LINE_HEIGHT;

const NOT_EDITABLE: &str = "This file can't be edited here: only a text file whose new side is the file on disk can.";
const STILL_READING: &str = "This file is still being read. Try again in a moment.";

/// How the lines of a change are marked in the editor's gutter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkKind {
    Added,
    Modified,
    /// Lines were removed before this line.
    Removed,
}

/// The new lines each change of `old` into `new` covers, with its kind.
fn change_marks(old: &str, new: &str) -> Vec<(std::ops::Range<usize>, MarkKind)> {
    Diff::new(old, new, &DiffOptions::default())
        .blocks()
        .iter()
        .map(|block| {
            let kind = match (block.old.is_empty(), block.new.is_empty()) {
                (true, _) => MarkKind::Added,
                (false, true) => MarkKind::Removed,
                (false, false) => MarkKind::Modified,
            };
            (block.new.clone(), kind)
        })
        .collect()
}

/// The bytes of `rope` that carry the gutter mark of a change covering its
/// lines `new`. A mark is drawn on every line its range touches and a range
/// that ends at a line's start does not touch that line, so the range of
/// added or changed lines ends inside the last of them (an empty last line
/// has no byte of its own and takes its line end with it); lines removed
/// before a line are an empty range at that line's start.
fn mark_range(rope: &Rope, new: &std::ops::Range<usize>, kind: MarkKind) -> std::ops::Range<usize> {
    let (lines, total) = (rope.lines_len().max(1), rope.len());
    match kind {
        MarkKind::Removed => {
            let offset = if new.start >= lines { total } else { rope.line_start_offset(new.start) };
            offset..offset
        }
        MarkKind::Added | MarkKind::Modified => {
            let first = new.start.min(lines - 1);
            let last = new.end.saturating_sub(1).clamp(first, lines - 1);
            let mut end = rope.line_end_offset(last);
            if end == rope.line_start_offset(last) {
                end = (end + 1).min(total);
            }
            rope.line_start_offset(first)..end
        }
    }
}

/// How edit mode ends for a file, once what could be written was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WayOut {
    /// The file changed on disk and the editor holds text the file does
    /// not: the editor stays until Ctrl+S has said which text stands.
    Stay,
    /// The file changed on disk and nothing typed here is missing from what
    /// was written: the rows come back and the change is read again.
    Reread,
    /// Nothing was written: the rows come back as they were.
    Rows,
    /// The rows come back as the diff of what was written.
    Diff,
}

/// `conflict`: the file no longer holds what was written here. `dirty`:
/// edits since the last write. `wrote`: something was written.
fn way_out(conflict: bool, dirty: bool, wrote: bool) -> WayOut {
    match (conflict, dirty, wrote) {
        (true, true, _) => WayOut::Stay,
        (true, false, _) => WayOut::Reread,
        (false, _, true) => WayOut::Diff,
        (false, _, false) => WayOut::Rows,
    }
}

/// Whether `own`, the file this surface itself wrote, is among the files a
/// change set reports as `changed`: that change is then not somebody
/// else's, and `own` is forgotten.
pub(super) fn own_change<T: PartialEq>(own: &mut Option<T>, changed: &[T]) -> Option<T> {
    own.take_if(|own| changed.contains(own))
}

/// A text as an editor holds it (`\n` line ends), and whether the file it
/// came from ends its lines with `\r\n`.
fn editor_text(text: String) -> (String, bool) {
    if text.contains("\r\n") { (text.replace("\r\n", "\n"), true) } else { (text, false) }
}

/// The file being edited.
pub(crate) struct Editing {
    pub file: FileId,
    path: PathBuf,
    /// The file's name, for what is said about it.
    name: SharedString,
    pub editor: Entity<EditorState>,
    /// The window the editor is in: ending edit mode gives the keys back to
    /// the rows there.
    window: AnyWindowHandle,
    /// The file ends its lines with `\r\n`: they are written back.
    crlf: bool,
    /// The old side, with `\n` line ends: the change marks are against it.
    old: Arc<str>,
    /// The text the file holds, as last read or written here.
    on_disk: Arc<str>,
    /// Edits since the file was last written.
    dirty: bool,
    /// Something was written since edit mode began: the file's diff is
    /// worked out again when it ends.
    wrote: bool,
    /// The file no longer holds what was written here: nothing more is
    /// written until Ctrl+S asks for it.
    pub conflict: bool,
    /// Counts the edits: work started for an earlier text is dropped.
    edits: u64,
    /// The lines the editor shows; the section is that tall.
    pub lines: usize,
    /// The line the caret was last seen on.
    caret: usize,
    lsp: Option<Rc<LspDocument>>,
    /// The editor's hover card.
    pub card: Option<Entity<HoverCard>>,
    marks: GutterDecorationCollection,
    saving: Option<Task<()>>,
    marking: Option<Task<()>>,
    /// The file is being read to see whether it still holds `on_disk`.
    checking: Option<Task<()>>,
    /// The diff of what was written is being worked out: the rows return
    /// when it is in.
    closing: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Editing {
    /// How tall the editor is.
    pub fn height(lines: usize) -> f32 {
        lines.max(1) as f32 * LINE_HEIGHT + EDIT_PAD
    }

    /// Whether edit mode is ending: the editor only waits for its rows.
    pub fn is_closing(&self) -> bool {
        self.closing.is_some()
    }

    /// Whether the editor holds text that was not written to the file.
    pub fn unsaved(&self) -> bool {
        self.dirty
    }
}

impl DiffSurface {
    /// The file whose rows are the editor right now.
    pub fn editing_file(&self) -> Option<FileId> {
        self.editing.as_ref().map(|editing| editing.file)
    }

    /// Whether `id` can be edited in place: a text file read and shown as
    /// rows, whose new side is the file on disk.
    pub(crate) fn can_edit(&self, id: FileId, cx: &App) -> bool {
        let shows = self.state(id).is_some_and(|state| matches!(state.body, BodyKind::Rows | BodyKind::Empty) && state.data.is_some());
        shows && self.set.read(cx).file(id).is_some_and(|file| file.new_path.is_some() && file.disk_path().is_some())
    }

    /// `E` or Enter: edit the file here.
    pub fn edit_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.file_here(self.here()) else {
            return;
        };
        let id = self.files[place].id;
        if self.can_edit(id, cx) || self.editing_file() == Some(id) {
            self.edit_file(id, window, cx);
        } else {
            let why = if self.files[place].body == BodyKind::Skeleton { STILL_READING } else { NOT_EDITABLE };
            cx.emit(SurfaceEvent::Notice(why.into()));
        }
    }

    /// Turn the rows of `id` into the editor on its file. The file is read
    /// from disk first: the editor opens on it only while it holds what the
    /// diff shows.
    pub fn edit_file(&mut self, id: FileId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editing) = &self.editing {
            if editing.file == id {
                if !editing.is_closing() {
                    editing.editor.update(cx, |editor, cx| editor.focus(window, cx));
                }
                return;
            }
            // One file at a time: the other one is written and closed first.
            self.edit_next = Some(id);
            self.finish_editing(cx);
            return;
        }
        if !self.can_edit(id, cx) {
            return;
        }
        let Some(data) = self.state(id).and_then(|state| state.data.clone()) else {
            return;
        };
        let Some(path) = self.set.read(cx).file(id).and_then(|file| file.disk_path().map(PathBuf::from)) else {
            return;
        };
        let revision = data.revision;
        let read = cx.background_executor().spawn({
            let path = path.clone();
            async move {
                std::fs::read(&path)
                    .map_err(|err| err.to_string())
                    .and_then(|bytes| String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_string()))
            }
        });
        self.edit_opening = Some(cx.spawn_in(window, async move |this, cx| {
            let text = read.await;
            let _ = this.update_in(cx, |this, window, cx| this.begin_editing(id, revision, path, text, window, cx));
        }));
    }

    /// The file of `id` was read: open the editor on it.
    fn begin_editing(
        &mut self,
        id: FileId,
        revision: u64,
        path: PathBuf,
        text: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_opening = None;
        let Some(place) = self.place(id) else {
            return;
        };
        let Some(data) = self.files[place].data.clone().filter(|data| data.revision == revision) else {
            return;
        };
        if self.editing.is_some() || !self.can_edit(id, cx) {
            return;
        }
        let name: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        let text = match text {
            Ok(text) => text,
            Err(why) => {
                cx.emit(SurfaceEvent::Notice(format!("{name} can't be edited here: {why}.").into()));
                return;
            }
        };
        if !same_text(&text, &data.new) {
            // The diff is of an older text; the change is read again.
            cx.emit(SurfaceEvent::Notice(format!("{name} changed on disk after this diff was read, so it can't be edited here yet. Open it in the editor, or try again once the diff shows what the file holds.").into()));
            self.set.update(cx, |set, cx| set.refresh(cx));
            return;
        }
        let (text, crlf) = editor_text(text);
        let (old, _) = editor_text(data.old.to_string());
        let old: Arc<str> = old.into();
        let language = language_for(&path);
        let t = tokens(cx);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .line_number_text_size(t.line_number_size)
                .indent_guides(true)
                .tab_size(TabSize { tab_size: 4, hard_tabs: false })
                .soft_wrap(false)
                // One row per line, and never a scroll of its own: the
                // surface scrolls the file.
                .folding(false)
                .scroll_beyond_last_line(Some(0))
                .default_value(text.clone())
        });
        let marks = editor.update(cx, |editor, cx| editor.create_gutter_decorations_collection(Vec::new(), cx));
        // The editor takes the file over from the diff's hold on it.
        self.close_card(cx);
        self.lookup.forget(id);
        let host = self.lookup.host().cloned();
        let lsp = host.as_ref().and_then(|host| lsp::attach(&editor, &path, &host.root, host.workspace.clone(), window, cx)).map(Rc::new);
        let card = host.map(|host| {
            let place = self.set.read(cx).file(id).map_or_else(|| path.to_string_lossy().into_owned(), |file| file.display.to_string());
            cx.new(|cx| {
                HoverCard::new(
                    HoverCardRequest { editor: editor.clone(), place, language, doc: lsp.clone(), workspace: host.workspace },
                    window,
                    cx,
                )
            })
        });
        let subscriptions = vec![
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edit_changed(cx);
                }
            }),
            cx.observe(&editor, |this, _, cx| this.follow_caret(cx)),
        ];
        let lines = Self::editor_lines(&editor, cx);
        let on_disk: Arc<str> = text.into();
        let initial = change_marks(&old, &on_disk);
        let editing = Editing {
            file: id,
            path,
            name,
            editor: editor.clone(),
            window: window.window_handle(),
            crlf,
            old,
            on_disk,
            dirty: false,
            wrote: false,
            conflict: false,
            edits: 0,
            lines,
            caret: 0,
            lsp,
            card,
            marks,
            saving: None,
            marking: None,
            checking: None,
            closing: None,
            _subscriptions: subscriptions,
        };
        // What stays where it is: the first line of the file on screen when
        // the viewport starts inside the file (a fold row at its top would
        // otherwise stand for the first line it hides, and the lines being
        // read would jump away); else whatever is at the top of the
        // viewport, so the header that was acted on does not move.
        let held = self.first_line_shown(place, &data);
        self.anchored(|this| {
            this.editing = Some(editing);
            this.files[place].found = None;
            this.lay_out(place, cx);
        });
        if let Some((line, y)) = held {
            let line_top = self.file_top(place) + f64::from(HEADER_HEIGHT) + line as f64 * f64::from(LINE_HEIGHT);
            self.scroll.shift(line_top - y - self.scroll.top);
            let max = self.max_scroll();
            self.scroll.clamp(max);
        }
        self.slide = None;
        if self.selection.is_some_and(|selection| selection.anchor.file == id || selection.head.file == id) {
            self.set_selection(None, cx);
        }
        if self.current.is_some_and(|(file, _)| file == id) {
            self.current = None;
        }
        if self.hover_block.is_some_and(|(file, _)| file == id) {
            self.hover_block = None;
        }
        if let Some(find) = &mut self.find
            && find.current.is_some_and(|(file, _)| file == id)
        {
            find.current = None;
        }
        self.set_marks(initial, cx);
        // The caret starts at the first change on screen, else at the top
        // line shown.
        let first = self.first_edit_line(place, &data);
        editor.update(cx, |editor, cx| {
            editor.set_cursor_position(gpui_kit::component::input::Position::new(first as u32, 0), window, cx);
            editor.focus(window, cx);
        });
        if let Some(editing) = &mut self.editing {
            editing.caret = first;
        }
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// The line the caret starts on: the first changed line of the new side
    /// that the viewport shows, else the first line it shows.
    fn first_edit_line(&self, place: usize, data: &FileData) -> usize {
        let top = self.file_top(place) + f64::from(HEADER_HEIGHT);
        let from = ((self.scroll.top + f64::from(HEADER_HEIGHT) - top) / f64::from(LINE_HEIGHT)).ceil().max(0.) as usize;
        let to = ((self.scroll.top + f64::from(self.geometry.height) - top) / f64::from(LINE_HEIGHT)).floor().max(0.) as usize;
        let last = data.diff.new_lines().len().saturating_sub(1);
        data.diff.blocks().iter().map(|block| block.new.start).find(|line| (from..to).contains(line)).unwrap_or(from).min(last)
    }

    /// The first line of the new side of file `place` that the viewport
    /// shows under the pinned header, and how far down the viewport its row
    /// starts. `None` when the viewport does not start inside the file's
    /// rows.
    fn first_line_shown(&self, place: usize, data: &FileData) -> Option<(usize, f64)> {
        let state = &self.files[place];
        let from = self.scroll.top - self.file_top(place);
        if from <= 0. || state.body != BodyKind::Rows {
            return None;
        }
        let (line, top) =
            model::first_new_line(&state.sheet, &data.diff, self.mode, state.wrapped.as_deref(), from + f64::from(HEADER_HEIGHT))?;
        let y = top - from;
        (y < f64::from(self.geometry.height)).then_some((line, y))
    }

    /// How many lines `editor` shows: one more than its text has line ends.
    fn editor_lines(editor: &Entity<EditorState>, cx: &App) -> usize {
        let text = editor.read(cx).text();
        text.offset_to_point(text.len()).row + 1
    }

    /// The text in the editor changed: the section follows its length, the
    /// change marks are worked out again, and the file is written once the
    /// keys rest.
    fn edit_changed(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        if editing.is_closing() {
            return;
        }
        editing.dirty = true;
        editing.edits += 1;
        let (id, edits) = (editing.file, editing.edits);
        let lines = Self::editor_lines(&editing.editor, cx);
        let grew = lines != editing.lines;
        editing.lines = lines;
        if grew && let Some(place) = self.place(id) {
            self.anchored(|this| this.lay_out(place, cx));
        }
        let Some(editing) = &mut self.editing else {
            return;
        };
        let (old, text) = (editing.old.clone(), editing.editor.read(cx).text().clone());
        editing.marking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MARKS_PAUSE).await;
            let marks = cx.background_executor().spawn(async move { change_marks(&old, &text.to_string()) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.editing.as_ref().is_some_and(|editing| editing.edits == edits) {
                    this.set_marks(marks, cx);
                }
            });
        }));
        if !editing.conflict {
            editing.saving = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVE_PAUSE).await;
                let _ = this.update(cx, |this, cx| {
                    this.save_edit(false, cx);
                });
            }));
        }
        cx.notify();
    }

    /// Mark the changed lines in the editor's gutter.
    fn set_marks(&mut self, marks: Vec<(std::ops::Range<usize>, MarkKind)>, cx: &mut Context<Self>) {
        let Some(editing) = &self.editing else {
            return;
        };
        let t = tokens(cx);
        let rope = editing.editor.read(cx).text().clone();
        let decorations = marks
            .into_iter()
            .map(|(new, kind)| {
                let color = match kind {
                    MarkKind::Removed => t.git_deleted,
                    MarkKind::Added => t.git_added,
                    MarkKind::Modified => t.git_modified,
                };
                GutterDecoration::new(mark_range(&rope, &new, kind)).with_color(color)
            })
            .collect();
        editing.marks.set(decorations, cx);
    }

    /// The editor was drawn or its caret moved: keep the caret's line in
    /// the viewport, which the surface scrolls.
    fn follow_caret(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        let caret = editing.editor.read(cx).cursor_position().line as usize;
        if caret == editing.caret {
            return;
        }
        editing.caret = caret;
        let id = editing.file;
        let Some(place) = self.place(id) else {
            return;
        };
        if self.files[place].body != BodyKind::Editing {
            return;
        }
        let line_top = self.file_top(place) + f64::from(HEADER_HEIGHT) + caret as f64 * f64::from(LINE_HEIGHT);
        let height = f64::from(self.geometry.height);
        // The pinned header covers the top of the viewport.
        let above = f64::from(HEADER_HEIGHT + CARET_MARGIN);
        let below = f64::from(LINE_HEIGHT + CARET_MARGIN);
        let top = self.scroll.target;
        if line_top < top + above {
            self.scroll_to(line_top - above, false, cx);
        } else if line_top + below > top + height {
            self.scroll_to(line_top + below - height, false, cx);
        }
    }

    /// Write the editor's text to its file. Without `force`, only while the
    /// file still holds what was last read or written here. Whether the
    /// file now holds the editor's text.
    pub(crate) fn save_edit(&mut self, force: bool, cx: &mut Context<Self>) -> bool {
        let Some(editing) = &mut self.editing else {
            return true;
        };
        editing.saving = None;
        if !editing.dirty && !(force && editing.conflict) {
            return !editing.conflict;
        }
        let text = editing.editor.read(cx).text().to_string();
        if !force {
            let untouched = std::fs::read_to_string(&editing.path).is_ok_and(|now| same_text(&now, &editing.on_disk));
            if !untouched {
                editing.conflict = true;
                cx.emit(SurfaceEvent::Notice(
                    format!(
                        concat!(
                            "{} changed on disk while it was edited here, so your text was not saved. ",
                            crate::actions::secondary_name!(),
                            "+S saves it over what the file holds now."
                        ),
                        editing.name
                    )
                    .into(),
                ));
                cx.notify();
                return false;
            }
        }
        let written =
            if editing.crlf { std::fs::write(&editing.path, text.replace('\n', "\r\n")) } else { std::fs::write(&editing.path, &text) };
        if let Err(err) = written {
            cx.emit(SurfaceEvent::Notice(format!("Could not save {}: {err}", editing.name).into()));
            return false;
        }
        editing.on_disk = text.into();
        editing.dirty = false;
        editing.wrote = true;
        editing.conflict = false;
        if let Some(lsp) = &editing.lsp {
            lsp.saved(cx);
        }
        cx.emit(SurfaceEvent::Saved { path: editing.path.clone(), asked: force });
        cx.notify();
        true
    }

    /// Ctrl+S in the editor: write the file now, over whatever it holds.
    pub fn save_edit_now(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = &self.editing else {
            return;
        };
        // A save that was asked for runs what a save runs, even when the
        // text was already written.
        if !editing.dirty && !editing.conflict {
            cx.emit(SurfaceEvent::Saved { path: editing.path.clone(), asked: true });
            return;
        }
        self.save_edit(true, cx);
    }

    /// The surface is going away (another change is shown, the pane
    /// closed): what was typed since the last write is written, under the
    /// same rule as every write that was not asked for.
    pub(crate) fn write_edit_on_release(&mut self, cx: &App) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        if !editing.dirty || editing.conflict || editing.is_closing() {
            return;
        }
        let text = editing.editor.read(cx).text().to_string();
        if std::fs::read_to_string(&editing.path).is_ok_and(|now| same_text(&now, &editing.on_disk)) {
            let written =
                if editing.crlf { std::fs::write(&editing.path, text.replace('\n', "\r\n")) } else { std::fs::write(&editing.path, &text) };
            if let Err(err) = written {
                log::warn!("could not save {}: {err}", editing.path.display());
            }
        }
    }

    /// The files on disk may have changed (the repository moved, an agent
    /// edited, the poll ran): when the edited file no longer holds what was
    /// last read or written here, the header says so at once and nothing
    /// more is written until Ctrl+S asks for it.
    pub fn check_edited_file(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        if editing.conflict || editing.is_closing() {
            return;
        }
        let (path, known) = (editing.path.clone(), editing.on_disk.clone());
        let read = cx.background_executor().spawn(async move { std::fs::read_to_string(&path).ok() });
        editing.checking = Some(cx.spawn(async move |this, cx| {
            let now = read.await;
            let _ = this.update(cx, |this, cx| {
                let Some(editing) = &mut this.editing else {
                    return;
                };
                // After a write of this editor's own, what was read says
                // nothing: that write is looked at in its turn.
                if editing.conflict || editing.is_closing() || !Arc::ptr_eq(&editing.on_disk, &known) {
                    return;
                }
                if now.is_some_and(|now| same_text(&now, &known)) {
                    return;
                }
                editing.conflict = true;
                editing.saving = None;
                let name = &editing.name;
                let notice = if editing.dirty {
                    format!(
                        concat!(
                            "{name} changed on disk while it was edited here, so your text is not saved. ",
                            crate::actions::secondary_name!(),
                            "+S saves it over what the file holds now."
                        ),
                        name = name
                    )
                } else {
                    format!(
                        concat!(
                            "{name} changed on disk while it was open here. Esc shows what it holds now; ",
                            crate::actions::secondary_name!(),
                            "+S saves the text here over it."
                        ),
                        name = name
                    )
                };
                cx.emit(SurfaceEvent::Notice(notice.into()));
                cx.notify();
            });
        }));
    }

    /// Done or Esc: write the file and give the section back to the diff,
    /// worked out again against the same old side. Whether edit mode is
    /// ending (or no file was being edited): `false` when the editor stays,
    /// because leaving would lose text.
    pub fn finish_editing(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(editing) = &self.editing else {
            return true;
        };
        if editing.is_closing() {
            return true;
        }
        // What was typed is written first, while the file still holds what
        // was last written here.
        if !editing.conflict && !self.save_edit(false, cx) {
            self.edit_next = None;
            return false;
        }
        let Some(id) = self.editing_file() else {
            return true;
        };
        let data = self.state(id).and_then(|state| state.data.clone());
        let Some(editing) = &mut self.editing else {
            return true;
        };
        editing.marking = None;
        editing.checking = None;
        let way = way_out(editing.conflict, editing.dirty, editing.wrote);
        match (way, data) {
            // A file that changed under the editor keeps the editor until
            // the user has said which text stands.
            (WayOut::Stay, _) => {
                cx.emit(SurfaceEvent::Notice(
                    format!(
                        concat!(
                            "{} changed on disk while it was edited here. ",
                            crate::actions::secondary_name!(),
                            "+S saves your text over it; closing now would lose your text."
                        ),
                        editing.name
                    )
                    .into(),
                ));
                self.edit_next = None;
                return false;
            }
            // The file holds another program's text and nothing typed here
            // is missing from it: its rows are read again.
            (WayOut::Reread, _) => {
                self.leave_editing(None, cx);
                self.set.update(cx, |set, cx| set.refresh(cx));
            }
            (WayOut::Rows, _) | (WayOut::Diff, None) => self.leave_editing(None, cx),
            (WayOut::Diff, Some(data)) => {
                // What the file holds now, with its own line ends.
                let text: Arc<str> = if editing.crlf { editing.on_disk.replace('\n', "\r\n").into() } else { editing.on_disk.clone() };
                cx.emit(SurfaceEvent::Saved { path: editing.path.clone(), asked: true });
                editing.editor.update(cx, |editor, cx| editor.set_readonly(true, cx));
                let hide = self.hide_whitespace;
                // The change set reports the file as changed: that is this
                // surface's own write, not news.
                if !same_text(&text, &data.new) {
                    self.own_write = Some(id);
                }
                let work = cx.background_executor().spawn({
                    let text = text.clone();
                    async move { FileData::new(data.revision, data.old.clone(), text, hide) }
                });
                editing.closing = Some(cx.spawn(async move |this, cx| {
                    let data = work.await;
                    let _ = this.update(cx, |this, cx| this.leave_editing(Some((data, hide)), cx));
                }));
                self.set.update(cx, |set, cx| set.file_written(id, text.to_string(), cx));
                cx.notify();
            }
        }
        true
    }

    /// Give the section of the edited file back to its rows: `data` is the
    /// diff of what was written, when anything was.
    fn leave_editing(&mut self, data: Option<(FileData, bool)>, cx: &mut Context<Self>) {
        let Some(id) = self.editing_file() else {
            return;
        };
        // Edit on another file ended this one: that file's header stays
        // where it was clicked, whatever height this file's rows come to.
        let next = self.edit_next.take();
        let next_y = next
            .and_then(|next| self.place(next))
            .map(|place| self.file_top(place) - self.scroll.top)
            .filter(|y| (0. ..f64::from(self.geometry.height)).contains(y));
        let mut left = None;
        match (self.place(id), data) {
            (Some(_), Some((data, hides))) => {
                // The line at the top of the viewport stays where it is (or
                // the fold that now holds it does): the rows come in as a
                // read of the file would bring them.
                left = self.editing.take();
                self.loaded(id, Ok(Loaded::Data(data, hides)), cx);
            }
            (Some(place), None) => self.anchored(|this| {
                left = this.editing.take();
                this.lay_out(place, cx);
            }),
            (None, _) => left = self.editing.take(),
        }
        self.slide = None;
        if let (Some(y), Some(place)) = (next_y, next.and_then(|next| self.place(next))) {
            self.scroll.shift(self.file_top(place) - y - self.scroll.top);
            let max = self.max_scroll();
            self.scroll.clamp(max);
        }
        if let Some(place) = self.place(id)
            && self.find.is_some()
        {
            self.search_file(place, cx);
        }
        self.pump(cx);
        if let Some(editing) = left {
            // The next file asked for is edited. The keys went back to the
            // rows when the editor that had them stopped being drawn (see
            // `keys_follow_editor`).
            let handle = editing.window;
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                if let Some(next) = next {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.edit_file(next, window, cx));
                    });
                }
                // The editor goes with its file's hold on the language server.
                drop(editing);
            });
        }
        cx.emit(SurfaceEvent::State);
        cx.notify();
    }

    /// The keys follow the editor: once the editor that had them is no
    /// longer drawn (edit mode ended, or its file was collapsed while the
    /// diff of what was written is worked out) the rows take them, so the
    /// focus is never left on something that is not there.
    pub(crate) fn keys_follow_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drawn = self.editing.as_ref().filter(|editing| self.state(editing.file).is_some_and(|state| state.body == BodyKind::Editing));
        match drawn {
            Some(editing) => {
                let handle = editing.editor.focus_handle(cx);
                self.editor_keys = handle.is_focused(window).then_some(handle);
            }
            None => {
                if let Some(handle) = self.editor_keys.take()
                    && handle.is_focused(window)
                {
                    self.focus.focus(window, cx);
                }
            }
        }
    }

    /// Let go of the editor's hover card and of a hover it is still asking
    /// for: the surface scrolled, so the name is no longer where it was.
    pub(crate) fn close_editor_hover(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = &self.editing {
            editing.editor.update(cx, |editor, cx| editor.clear_hover_state(cx));
        }
    }

    /// The edited file left the change: write what was typed and let go.
    pub(crate) fn drop_editing_if_gone(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.editing_file() else {
            return;
        };
        if self.places.contains_key(&id) {
            return;
        }
        self.save_edit(false, cx);
        self.leave_editing(None, cx);
    }

    /// The editor that stands in for the rows of file `place`.
    pub(crate) fn editor_body(&mut self, place: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = self.files[place].id;
        let Some(editing) = self.editing.as_ref().filter(|editing| editing.file == id) else {
            return div().into_any_element();
        };
        // The lane keeps the host's marks, on the lines the viewport shows.
        let lane = self.host.clone().map(|host| {
            let top = self.file_top(place) + f64::from(HEADER_HEIGHT);
            let first = ((self.scroll.top - top) / f64::from(LINE_HEIGHT)).floor().max(0.) as usize;
            let last = (((self.scroll.top + f64::from(self.geometry.height) - top) / f64::from(LINE_HEIGHT)).ceil().max(0.) as usize)
                .min(editing.lines);
            (first..last)
                .filter_map(|line| {
                    let mark = (host.lane)(LaneCell { file: id, side: dove_diff::Side::New, line, hovered: false }, window, cx)?;
                    Some(div().absolute().left_0().top(px(line as f32 * LINE_HEIGHT)).w(px(LANE)).h(px(LINE_HEIGHT)).child(mark))
                })
                .collect::<Vec<_>>()
        });
        h_flex()
            .id(("diff-editor", self.files[place].serial))
            .size_full()
            .items_start()
            .block_mouse_except_scroll()
            .border_l_1()
            .border_r_1()
            .border_b_1()
            .border_color(t.accent_border)
            .child(div().relative().flex_none().w(px(LANE - 1.)).h_full().children(lane.unwrap_or_default()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .key_context(EDIT_CONTEXT)
                    .on_action(cx.listener(|this, _: &super::FinishEdit, _, cx| {
                        this.finish_editing(cx);
                    }))
                    .on_action(cx.listener(|this, _: &super::SaveEdit, _, cx| this.save_edit_now(cx)))
                    .child(
                        // No padding of its own: line `n` is `n` rows down,
                        // which the lane, the scroll and the caret count on.
                        Editor::new(&editing.editor)
                            .bordered(false)
                            .appearance(false)
                            .xsmall()
                            .font_family(t.mono_font.clone())
                            .text_size(t.mono_size)
                            .line_height(px(LINE_HEIGHT))
                            .h_full(),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn changes_are_marked_by_what_they_do_to_the_new_side() {
        let old = "one\ntwo\nthree\nfour\nfive\n";
        let new = "one\n2\nthree\nfive\nsix\n";
        assert_eq!(change_marks(old, new), vec![(1..2, MarkKind::Modified), (3..3, MarkKind::Removed), (4..5, MarkKind::Added)]);
        assert_eq!(change_marks(old, old), vec![]);
    }

    #[test]
    fn a_file_keeps_its_line_ends_and_the_editor_gets_plain_ones() {
        assert_eq!(editor_text("a\r\nb\r\n".into()), ("a\nb\n".to_string(), true));
        assert_eq!(editor_text("a\nb\n".into()), ("a\nb\n".to_string(), false));
    }

    #[test]
    fn the_editor_is_as_tall_as_its_lines() {
        assert_eq!(Editing::height(0), LINE_HEIGHT + EDIT_PAD);
        assert_eq!(Editing::height(20_000), 20_000. * LINE_HEIGHT + EDIT_PAD);
    }

    #[test]
    fn a_surfaces_own_write_is_recognised_once() {
        let mut own = Some(7);
        // Other files changing leave it waiting for its own.
        assert_eq!(own_change(&mut own, &[3, 4]), None);
        assert_eq!(own, Some(7));
        assert_eq!(own_change(&mut own, &[3, 7]), Some(7));
        // The next change of that file is somebody else's.
        assert_eq!(own_change(&mut own, &[7]), None);
    }

    #[test]
    fn a_mark_covers_every_line_of_its_change_and_no_other() {
        // Lines: "a", "b", "", "c", and the empty line after the last end.
        let rope = Rope::from("a\nb\n\nc\n");
        // Through a non-empty last line: to that line's end.
        assert_eq!(mark_range(&rope, &(0..2), MarkKind::Added), 0..3);
        // An empty last line is in the range by its line end, which stops
        // at the start of the next line and so does not mark it.
        assert_eq!(mark_range(&rope, &(1..3), MarkKind::Added), 2..5);
        assert_eq!(mark_range(&rope, &(2..3), MarkKind::Modified), 4..5);
        // Removed lines are a boundary at the line they were before.
        assert_eq!(mark_range(&rope, &(3..3), MarkKind::Removed), 5..5);
        assert_eq!(mark_range(&rope, &(9..9), MarkKind::Removed), 7..7);
        // Lines past the end are the last line.
        assert_eq!(mark_range(&rope, &(3..9), MarkKind::Added), 5..7);
    }

    #[test]
    fn edit_mode_ends_without_losing_text_or_another_programs_write() {
        // Text the file does not hold, and the file changed: stay.
        assert_eq!(way_out(true, true, false), WayOut::Stay);
        assert_eq!(way_out(true, true, true), WayOut::Stay);
        // The file changed and nothing here is unwritten: read it again.
        assert_eq!(way_out(true, false, false), WayOut::Reread);
        assert_eq!(way_out(true, false, true), WayOut::Reread);
        assert_eq!(way_out(false, false, true), WayOut::Diff);
        assert_eq!(way_out(false, false, false), WayOut::Rows);
    }
}
