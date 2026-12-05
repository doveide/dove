//! Signature help: the signature of the call being typed, above the cursor,
//! with the parameter the cursor is on highlighted.
//!
//! A file pane's editor asks its language server when one of the server's
//! trigger characters is typed (`(`, `,`), and again on every edit and
//! cursor move while the help shows, so the highlight follows the cursor.
//! It goes when the server says the cursor left the call, when the editor
//! loses focus, and on Escape.

use std::{rc::Rc, time::Duration};

use gpui_kit::component::{
    h_flex,
    input::{EditorState, InputEvent},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    lsp::{LspDocument, Signature},
    motion,
    theme::tokens,
};

const MAX_WIDTH: f32 = 560.;
const FADE_IN: Duration = Duration::from_millis(120);

pub struct SignatureHelp {
    editor: Entity<EditorState>,
    doc: Option<Rc<LspDocument>>,
    shown: Option<Signature>,
    /// Where the help is anchored: the cursor when it opened.
    anchor: usize,
    /// The cursor and text length last asked about.
    asked: Option<(usize, usize)>,
    /// The text's length at the last edit: text that grew was typed.
    text_len: usize,
    _request: Task<()>,
    _subscriptions: [Subscription; 2],
}

impl SignatureHelp {
    pub fn new(
        editor: Entity<EditorState>,
        doc: Option<Rc<LspDocument>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = [
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited(cx);
                }
            }),
            cx.observe_in(&editor, window, |this, _, window, cx| this.cursor_moved(window, cx)),
        ];
        let text_len = editor.read(cx).text().len();
        Self {
            editor,
            doc,
            shown: None,
            anchor: 0,
            asked: None,
            text_len,
            _request: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    /// The editor's file has another server from now on (it was renamed).
    pub fn set_doc(&mut self, doc: Option<Rc<LspDocument>>, cx: &mut Context<Self>) {
        self.doc = doc;
        self.dismiss(cx);
    }

    /// Hide the help until the next trigger character.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self._request = Task::ready(());
        self.asked = None;
        if self.shown.take().is_some() {
            cx.notify();
        }
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        let (cursor, len, typed) = {
            let editor = self.editor.read(cx);
            let (cursor, text) = (editor.cursor(), editor.text());
            let grew = text.len() > self.text_len;
            let typed = grew.then(|| text.chars_at(cursor).reversed().next()).flatten();
            (cursor, text.len(), typed)
        };
        self.text_len = len;
        let Some((triggers, retriggers)) = self.doc.as_ref().and_then(|doc| doc.signature_triggers(cx)) else {
            self.dismiss(cx);
            return;
        };
        let among = |characters: &[String]| typed.filter(|typed| characters.iter().any(|one| one.ends_with(*typed)));
        if let Some(trigger) = among(&triggers) {
            self.ask(cursor, len, Some(trigger), cx);
        } else if self.shown.is_some() || self.asked.is_some() {
            self.ask(cursor, len, among(&retriggers), cx);
        }
    }

    /// The editor drew again: with the help showing, the cursor may have
    /// moved to another parameter or out of the call.
    fn cursor_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown.is_none() {
            return;
        }
        let (cursor, len, focused) = {
            let editor = self.editor.read(cx);
            (editor.cursor(), editor.text().len(), editor.focus_handle(cx).is_focused(window))
        };
        if !focused {
            self.dismiss(cx);
        } else if self.asked != Some((cursor, len)) && len == self.text_len {
            self.ask(cursor, len, None, cx);
        }
    }

    fn ask(&mut self, cursor: usize, len: usize, trigger: Option<char>, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else {
            return;
        };
        if self.shown.is_none() {
            self.anchor = cursor;
        }
        self.asked = Some((cursor, len));
        let rope = self.editor.read(cx).text().clone();
        let help = doc.signature_help(&rope, cursor, trigger, self.shown.is_some(), cx);
        self._request = cx.spawn(async move |this, cx| {
            let result = help.await;
            let _ = this.update(cx, |this, cx| {
                this.shown = match result {
                    Ok(signature) => signature,
                    Err(err) => {
                        log::debug!("signature help: {err:#}");
                        None
                    }
                };
                if this.shown.is_none() {
                    this.asked = None;
                }
                cx.notify();
            });
        });
    }
}

impl Render for SignatureHelp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(signature) = self.shown.clone() else {
            return Empty.into_any_element();
        };
        // Scrolled out of view: nothing to stand over.
        let anchor = self.anchor.min(self.editor.read(cx).text().len());
        let Some(bounds) = self.editor.read(cx).range_to_bounds(&(anchor..anchor)) else {
            return Empty.into_any_element();
        };
        let t = tokens(cx);
        let highlights = signature.parameter.clone().map(|range| {
            (
                range,
                HighlightStyle {
                    color: Some(t.accent),
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                },
            )
        });
        let label = StyledText::new(SharedString::from(signature.label.clone())).with_highlights(highlights);
        let note = |text: String| div().text_size(px(11.5)).text_color(t.text_muted).child(text);
        let fade = motion::duration(FADE_IN, cx);
        let card = v_flex()
            .id("signature-help")
            .max_w(px(MAX_WIDTH))
            .px(px(10.))
            .py(px(6.))
            .gap(px(3.))
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .text_color(t.text_secondary)
            .child(
                h_flex()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div()
                            .min_w_0()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .child(label),
                    )
                    .when(signature.count > 1, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(t.line_number)
                                .child(format!("{}/{}", signature.index + 1, signature.count)),
                        )
                    }),
            )
            .children(signature.parameter_doc.map(note))
            .children(signature.doc.map(note))
            .with_animation("signature-help-in", Animation::new(fade), |card, t| card.opacity(t));
        deferred(
            anchored()
                .anchor(Anchor::BottomLeft)
                .position(point(bounds.left() - px(10.), bounds.top() - px(4.)))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(1)
        .into_any_element()
    }
}
