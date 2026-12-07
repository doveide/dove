//! Rename in place ("Editor · more interactions", Rename (F2)): a small
//! input over the symbol itself holding its name selected, and under it a
//! hint that says how many places change before Enter: "Enter renames 6
//! places in 3 files · Shift Enter preview".
//!
//! Opened from a file pane (F2 on the cursor's symbol). The count comes
//! from the language server's references. Enter asks the server to rename
//! the symbol everywhere and applies its edit: in the editors of the open
//! files, on disk for the rest. Shift Enter lists the places first (the
//! pane's references list). Escape or a click outside cancels. What the
//! server refuses (a keyword, a name already taken) shows in the hint,
//! and the input stays open.

use std::{collections::HashSet, rc::Rc, time::Duration};

use gpui_kit::component::{
    h_flex,
    input::{EditorState, Escape, Input, InputEvent, InputState, Rope},
    v_flex,
};
use gpui_kit::*;

use crate::{
    chrome::floating::{self, Afloat},
    lsp::{self, LspDocument, RenameTarget},
    motion,
    project::NoticeLevel,
    theme::tokens,
    workspace::notify,
};

/// The input's least width, and the mono width of one character at 12.5.
const MIN_WIDTH: f32 = 110.;
const CHAR_WIDTH: f32 = 7.5;
const FADE_IN: Duration = Duration::from_millis(120);

/// What a file pane hands the popover.
pub struct RenameRequest {
    pub editor: Entity<EditorState>,
    pub doc: Rc<LspDocument>,
    /// The editor's text when the server said what a rename renames.
    pub rope: Rope,
    pub target: RenameTarget,
}

pub enum RenameEvent {
    /// Closed, renamed or not; `refocus` when the editor should get focus back.
    Dismissed { refocus: bool },
    /// Shift Enter: list the places the rename changes (the symbol at this
    /// byte offset's references).
    Preview { offset: usize },
}

pub struct RenamePopover {
    input: Entity<InputState>,
    doc: Rc<LspDocument>,
    rope: Rope,
    target: RenameTarget,
    /// Places and files the rename changes, once the server has counted.
    count: Option<(usize, usize)>,
    /// Why the server refused the last name.
    error: Option<SharedString>,
    /// Asking the server; Enter waits for it.
    renaming: Option<Task<()>>,
    /// Window coordinates of the input's top left: over the symbol.
    anchor: Point<Pixels>,
    closed: bool,
    _input_events: Subscription,
    _counting: Task<()>,
    afloat: Afloat,
}

impl EventEmitter<RenameEvent> for RenamePopover {}

impl RenamePopover {
    /// Shows the symbol's name selected, over the symbol, and takes focus.
    pub fn new(request: RenameRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let anchor = {
            let editor = request.editor.read(cx);
            let bounds = editor
                .range_to_bounds(&request.target.range)
                .unwrap_or_else(|| Bounds::new(editor.input_bounds().origin, size(px(0.), px(0.))));
            // The name in the input sits where it is in the code: past the
            // border and the 6px padding, the 22px input centred on the line.
            point(bounds.left() - px(7.), bounds.top() + (bounds.size.height - px(22.)) / 2.)
        };
        let name = request.target.name.clone();
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(name.clone(), window, cx);
            input.set_selected_range(0..name.len(), cx);
            input
        });
        let input_events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { shift: true, .. } => {
                cx.emit(RenameEvent::Preview { offset: this.target.range.start });
            }
            InputEvent::PressEnter { .. } => this.confirm(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let places = request.doc.references(&request.rope, request.target.range.start, cx);
        let counting = cx.spawn(async move |this, cx| {
            let Ok(places) = places.await else { return };
            let files = places.iter().map(|place| place.path.as_path()).collect::<HashSet<_>>().len();
            let count = (places.len(), files);
            let _ = this.update(cx, |this, cx| {
                this.count = Some(count);
                cx.notify();
            });
        });
        Self {
            input,
            doc: request.doc,
            rope: request.rope,
            target: request.target,
            count: None,
            error: None,
            renaming: None,
            anchor,
            closed: false,
            _input_events: input_events,
            _counting: counting,
            afloat: floating::enter(floating::Kind::Rename, window, cx),
        }
    }

    pub fn anchor(&self) -> Point<Pixels> {
        self.anchor
    }

    /// Give the input the keys back (the preview list closed).
    pub fn focus_input(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn dismiss(&mut self, refocus: bool, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.closed = true;
        cx.emit(RenameEvent::Dismissed { refocus });
    }

    /// Enter: rename to what the input holds. The same name, or none, is a
    /// cancel.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() || self.closed {
            return;
        }
        let new_name = self.input.read(cx).value().trim().to_owned();
        if new_name.is_empty() || new_name == self.target.name {
            self.dismiss(true, cx);
            return;
        }
        let old_name = self.target.name.clone();
        let rename = self.doc.rename(&self.rope, &self.target, new_name.clone(), cx);
        self.error = None;
        self.renaming = Some(cx.spawn_in(window, async move |this, cx| {
            let result = rename.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.renaming = None;
                match result {
                    Ok(files) => {
                        let text = match files {
                            0 => format!("Nothing to rename {old_name} in"),
                            1 => format!("Renamed {old_name} to {new_name} in 1 file"),
                            files => format!("Renamed {old_name} to {new_name} in {files} files"),
                        };
                        let level = if files == 0 { NoticeLevel::Info } else { NoticeLevel::Success };
                        notify(window, cx, level, text);
                        this.dismiss(true, cx);
                    }
                    Err(err) => this.error = Some(lsp::error_text(&err).into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

/// "renames 6 places in 3 files" (the hint's words after "Enter").
fn count_line(places: usize, files: usize) -> String {
    let places = if places == 1 { "1 place".to_string() } else { format!("{places} places") };
    let files = if files == 1 { "1 file".to_string() } else { format!("{files} files") };
    format!("renames {places} in {files}")
}

impl Render for RenamePopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let typed = self.input.read(cx).value().chars().count();
        let width = MIN_WIDTH.max(typed as f32 * CHAR_WIDTH + 20.);
        let hint = h_flex()
            .flex_none()
            .gap(px(6.))
            .py(px(4.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1a))
            .text_size(px(11.5))
            .whitespace_nowrap();
        let hint = match (&self.error, self.renaming.is_some(), self.count) {
            (Some(error), _, _) => hint.child(div().text_color(t.red).child(error.clone())),
            (None, true, _) => hint.child(div().text_color(t.text_muted).child("Renaming…")),
            (None, false, count) => hint
                .child(div().font_family(t.mono_font.clone()).text_size(px(10.5)).text_color(t.text_secondary).child("Enter"))
                .child(div().text_color(t.text_secondary).child(match count {
                    Some((places, files)) => count_line(places, files),
                    None => "renames it everywhere".to_string(),
                }))
                .child(div().text_color(t.text_muted).child("· Shift Enter preview")),
        };

        let fade = motion::duration(FADE_IN, cx);
        v_flex()
            .id("rename")
            .key_context("DoveRename")
            .gap(px(5.))
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.dismiss(true, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| this.dismiss(true, cx)))
            .child(
                div()
                    .w(px(width))
                    .h(px(22.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(t.blue)
                    .font_family(t.mono_font.clone())
                    .child(
                        Input::new(&self.input)
                            .appearance(false)
                            .px_0()
                            .text_size(px(12.5)),
                    ),
            )
            .child(hint)
            .with_animation("rename-in", Animation::new(fade), |popover, t| popover.opacity(t))
    }
}

/// The popover anchored where it belongs, above the pane's content.
pub fn overlay(popover: &Entity<RenamePopover>, cx: &App) -> impl IntoElement + use<> {
    let rename = popover.read(cx);
    floating::layer(&rename.afloat, rename.anchor(), popover.clone())
}

#[cfg(test)]
mod tests {
    use super::count_line;

    #[test]
    fn the_hint_counts_places_and_files() {
        assert_eq!(count_line(6, 3), "renames 6 places in 3 files");
        assert_eq!(count_line(1, 1), "renames 1 place in 1 file");
    }
}
