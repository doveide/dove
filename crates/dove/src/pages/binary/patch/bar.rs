//! The patch bar over a function document whose instructions a set
//! changes (frame C4's "patchbar"): "Editing instructions in the patch
//! default-utf8 · notepad.exe itself never changes".

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;

use super::PatchSet;
use crate::theme::{tokens, with_alpha};

pub struct PatchBar {
    set: Entity<PatchSet>,
    _subscription: Subscription,
}

impl PatchBar {
    pub fn new(set: Entity<PatchSet>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&set, |_, _, cx| cx.notify());
        Self { set, _subscription: subscription }
    }
}

impl Render for PatchBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let set = self.set.read(cx);
        let file = set.session.read(cx).get(set.key).map(|binary| binary.name.clone()).unwrap_or_default();
        h_flex()
            .id("binary-patch-bar")
            .flex_none()
            .w_full()
            .h(px(30.))
            .gap(px(8.))
            .pl(px(16.))
            .pr(px(12.))
            .bg(with_alpha(t.yellow, 0x12))
            .border_b_1()
            .border_color(t.veil(0x0d))
            .whitespace_nowrap()
            .overflow_hidden()
            .child(Icon::new(IconName::Pencil).size(px(11.)).text_color(t.yellow))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child(format!("Editing instructions in the patch {}", set.name)),
            )
            .child(div().min_w_0().text_size(px(12.)).text_color(t.text_muted).child(format!("· {file} itself never changes")))
    }
}
