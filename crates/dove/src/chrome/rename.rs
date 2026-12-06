//! The rename popover: a small glass input under a symbol, holding its
//! name (the references popover's look).
//!
//! Opened from a file pane (F2 on the cursor's symbol). Enter asks the
//! language server to rename the symbol everywhere and applies its edit: in
//! the editors of the open files, on disk for the rest. Escape or a click
//! outside cancels. What the server refuses (a keyword, a name already
//! taken) is shown under the input, which stays open.

use std::{rc::Rc, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{EditorState, Escape, Input, InputEvent, InputState, Rope},
    v_flex,
};
use gpui_kit::*;

use crate::{
    lsp::{self, LspDocument, RenameTarget},
    motion,
    project::NoticeLevel,
    theme::tokens,
    workspace::notify,
};

const WIDTH: f32 = 300.;
const HEADER_HEIGHT: f32 = 28.;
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
}

pub struct RenamePopover {
    input: Entity<InputState>,
    doc: Rc<LspDocument>,
    rope: Rope,
    target: RenameTarget,
    /// Why the server refused the last name.
    error: Option<SharedString>,
    /// Asking the server; Enter waits for it.
    renaming: Option<Task<()>>,
    /// Window coordinates of the popover's top left.
    anchor: Point<Pixels>,
    closed: bool,
    _input_events: Subscription,
}

impl EventEmitter<RenameEvent> for RenamePopover {}

impl RenamePopover {
    /// Shows the symbol's name selected, and takes focus.
    pub fn new(request: RenameRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let anchor = {
            let editor = request.editor.read(cx);
            let bounds = editor
                .range_to_bounds(&request.target.range)
                .unwrap_or_else(|| Bounds::new(editor.input_bounds().origin, size(px(0.), px(0.))));
            point(bounds.left() - px(10.), bounds.bottom() + px(4.))
        };
        let name = request.target.name.clone();
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(name.clone(), window, cx);
            input.set_selected_range(0..name.len(), cx);
            input
        });
        let input_events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.confirm(window, cx),
            InputEvent::Change if this.error.take().is_some() => cx.notify(),
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        Self {
            input,
            doc: request.doc,
            rope: request.rope,
            target: request.target,
            error: None,
            renaming: None,
            anchor,
            closed: false,
            _input_events: input_events,
        }
    }

    pub fn anchor(&self) -> Point<Pixels> {
        self.anchor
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

impl Render for RenamePopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let header = h_flex()
            .w_full()
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .px(px(8.))
            .gap(px(7.))
            .child(Icon::new(IconName::PencilLine).size(px(14.)).text_color(t.text_secondary))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_muted)
                    .child("Rename"),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child(self.target.name.clone()),
            );
        let note = match (&self.error, self.renaming.is_some()) {
            (Some(error), _) => div().text_color(t.danger).child(error.clone()),
            (None, true) => div().text_color(t.text_muted).child("Asking the language server…"),
            (None, false) => div().text_color(t.line_number).child("Enter renames it everywhere · Esc cancels"),
        };

        let fade = motion::duration(FADE_IN, cx);
        v_flex()
            .id("rename")
            .key_context("DoveRename")
            // The code under the popover is not under the pointer.
            .occlude()
            .w(px(WIDTH))
            .p(px(6.))
            .gap(px(4.))
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.dismiss(true, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| this.dismiss(true, cx)))
            .child(header)
            .child(
                div()
                    .px(px(4.))
                    .font_family(t.mono_font.clone())
                    .child(Input::new(&self.input).text_size(px(13.))),
            )
            .child(note.px(px(8.)).pb(px(2.)).text_size(px(11.)))
            .with_animation("rename-in", Animation::new(fade), |popover, t| popover.opacity(t))
    }
}

/// The popover anchored where it belongs, above the pane's content.
pub fn overlay(popover: &Entity<RenamePopover>, cx: &App) -> impl IntoElement + use<> {
    deferred(
        anchored()
            .position(popover.read(cx).anchor())
            .snap_to_window_with_margin(px(8.))
            .child(popover.clone()),
    )
    .with_priority(1)
}
