//! The card under a call to a native method (frame D1's "NativeBridge.decrypt
//! is native code"): which library export the engine linked it to
//! (`android_jni_binding`), how sure it is, and a way into the native
//! code. Shown under the call's line through the C view's decorations.

use std::path::Path;

use dove_binary::wire::{
    apk::{BindingState, JniBinding, jni_export},
    dex,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::parts;
use crate::{
    binary::session::{BinaryKey, BinarySession},
    panes::file_icon,
    theme::tokens,
};

/// The card: the native method, its binding and the library member.
pub struct JniCard {
    session: Entity<BinarySession>,
    /// The APK.
    key: BinaryKey,
    method: dex::Method,
    binding: JniBinding,
    _task: Option<Task<()>>,
}

impl JniCard {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, method: dex::Method, binding: JniBinding) -> Self {
        Self { session, key, method, binding, _task: None }
    }

    /// The export the method links to: the engine's, else the name the JNI
    /// specification gives it (shown as what it should be called).
    fn symbol(&self) -> String {
        self.binding.symbol.clone().unwrap_or_else(|| jni_export(&self.method.class, &self.method.name))
    }

    /// The words under the link, in the design's form.
    fn explanation(&self) -> String {
        let signature = self.method.signature();
        match self.binding.state {
            BindingState::Complete => format!(
                "Matched by its exported name and its signature {signature}. The library load and the export agree; which code runs is still decided when the app runs."
            ),
            BindingState::Unsupported | BindingState::Failed => {
                let why =
                    self.binding.diagnostic.clone().unwrap_or_else(|| "the engine could not follow how the library is loaded".to_owned());
                format!("Expected by its exported name and its signature {signature}. The match is inferred: {why}.")
            }
        }
    }

    /// Open the library on its own, at the export.
    fn open_native(&mut self, cx: &mut Context<Self>) {
        let Some((_, name, id)) = self.binding.library.clone() else {
            return;
        };
        let file = Path::new(&name).file_name().map(|file| file.to_string_lossy().into_owned()).unwrap_or(name);
        let (address, symbol) = (self.binding.address, self.symbol());
        let session = self.session.clone();
        let Some(member) = session.update(cx, |session, cx| session.open_member(self.key, id, file, cx)) else {
            return;
        };
        let show = session.update(cx, |session, cx| {
            let target = crate::binary::session::Target { function: address.is_none().then_some(symbol), address };
            session.show(member, target, cx)
        });
        self._task = Some(cx.spawn(async move |_, cx| {
            if let Err(message) = show.await {
                session.update(cx, |session, cx| session.note(Some(member), crate::binary::session::NoteLevel::Warning, message, cx));
            }
        }));
    }
}

impl Render for JniCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (state, color) = match self.binding.state {
            BindingState::Complete => ("complete", t.green),
            BindingState::Unsupported | BindingState::Failed => ("partial", t.yellow),
        };
        let library = self.binding.library.as_ref().map(|(_, name, _)| name.clone()).unwrap_or_default();
        let file = Path::new(&library).file_name().map(|file| file.to_string_lossy().into_owned()).unwrap_or_default();
        div().flex().w_full().pt(px(4.)).pb(px(8.)).pl(px(117.)).pr(px(14.)).child(
            v_flex()
                .id("binary-jni-card")
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .pt(px(9.))
                .pb(px(10.))
                .px(px(12.))
                .rounded(px(8.))
                .bg(t.card_bg)
                .border_1()
                .border_color(t.veil(0x1a))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(Icon::new(IconName::ArrowLeftRight).size(px(13.)).text_color(t.text_secondary))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(format!("{} is native code", self.method.title())),
                        )
                        .child(div().flex_1())
                        .child(parts::chip(state, color)),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(file_icon(Path::new(&file), t.text_secondary, &t).size(px(14.)))
                        .child(div().text_size(px(12.)).text_color(t.text).child(file))
                        .child(Icon::new(IconName::ChevronRight).size(px(10.)).text_color(t.text_faint))
                        .child(
                            div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.syntax.function).child(self.symbol()),
                        ),
                )
                .child(div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(self.explanation()))
                .when(self.binding.library.is_some(), |card| {
                    card.child(
                        h_flex().gap(px(14.)).child(
                            div()
                                .id("binary-jni-open")
                                .cursor_pointer()
                                .role(accesskit::Role::Link)
                                .text_size(px(11.5))
                                .text_color(t.blue)
                                .child("Open the native code")
                                .on_click(cx.listener(|this, _, _, cx| this.open_native(cx))),
                        ),
                    )
                }),
        )
    }
}
