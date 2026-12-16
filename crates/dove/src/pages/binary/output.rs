//! The bottom panel's Output: the engine's log for this project, oldest
//! first: each binary opening and what was read from it, the whole-file
//! analysis as it goes, and the warnings and errors on the way
//! ([`BinarySession::notes`]). It keeps to the end while new lines come.

use std::time::SystemTime;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use crate::{
    binary::session::{BinarySession, Note, NoteLevel},
    theme::{Tokens, tokens},
};

const ROW: f32 = 20.;

pub struct OutputView {
    session: Entity<BinarySession>,
    scroll: UniformListScrollHandle,
    /// How many notes were drawn: more scroll to the end.
    seen: usize,
    _subscription: Subscription,
}

impl OutputView {
    pub fn new(session: Entity<BinarySession>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&session, |this, session, cx| {
            let count = session.read(cx).notes().len();
            if count != this.seen {
                this.seen = count;
                this.scroll.scroll_to_item(count.saturating_sub(1), ScrollStrategy::Bottom);
                cx.notify();
            }
        });
        let seen = session.read(cx).notes().len();
        Self { session, scroll: UniformListScrollHandle::new(), seen, _subscription: subscription }
    }
}

/// "14:02:07", local time of day.
fn clock(at: SystemTime) -> String {
    let local = chrono::DateTime::<chrono::Local>::from(at);
    local.format("%H:%M:%S").to_string()
}

fn render_note(ix: usize, note: &Note, t: &Tokens) -> AnyElement {
    let color = match note.level {
        NoteLevel::Info => t.text_secondary,
        NoteLevel::Warning => t.warning,
        NoteLevel::Error => t.danger,
    };
    h_flex()
        .id(("binary-output-note", ix))
        .h(px(ROW))
        .w_full()
        .gap(px(10.))
        .px(px(8.))
        .items_center()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .child(div().flex_none().text_color(t.text_faint).child(clock(note.at)))
        .children(note.binary.clone().map(|binary| div().flex_none().text_color(t.text_muted).child(binary)))
        .child(div().min_w_0().truncate().text_color(color).child(note.text.clone()))
        .into_any_element()
}

impl Render for OutputView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = self.session.read(cx).notes().len();
        if count == 0 {
            return super::empty_state(
                "binary-output-empty",
                IconName::ScrollText,
                "Nothing logged yet".into(),
                "What the engine does with this project's binaries shows here.".into(),
                &t,
            )
            .into_any_element();
        }
        v_flex()
            .id("binary-output")
            .size_full()
            .py(px(6.))
            .px(px(8.))
            .child(
                uniform_list("binary-output-rows", count, {
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        let t = tokens(cx);
                        let notes = this.session.read(cx).notes();
                        range.filter_map(|ix| notes.get(ix).map(|note| render_note(ix, note, &t))).collect::<Vec<_>>()
                    })
                })
                .flex_1()
                .track_scroll(&self.scroll),
            )
            .into_any_element()
    }
}
