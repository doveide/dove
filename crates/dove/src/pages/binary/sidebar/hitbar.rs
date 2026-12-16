//! B2's hit bar: in the function document a search hit opened, "Hit 1 of
//! 6 for the constant 0xfeff · at 0x14000d3a1, line 8" with ↑ ↓ to the
//! previous and next hit. The hit lines of that function are lit through
//! the C view's `Source::Search` decorations: the current one stronger.

use dove_binary::wire::search::SearchKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;

use super::search::SearchTab;
use crate::{
    binary::session::BinaryKey,
    kit::Control as _,
    pages::binary::code::{CodeView, Decoration, Source},
    theme::{tokens, with_alpha},
};

/// What the bar says of the search ("the constant 0xfeff").
pub(super) fn subject(kind: SearchKind, query: &str) -> String {
    match kind {
        SearchKind::Text => format!("the text \"{query}\""),
        SearchKind::Bytes => format!("the bytes {query}"),
        SearchKind::Instructions => format!("the instructions {query}"),
        SearchKind::Constants => format!("the constant {query}"),
    }
}

/// The bar's first words: "Hit 1 of 6 for the constant 0xfeff".
pub(super) fn headline(index: usize, total: usize, kind: SearchKind, query: &str) -> String {
    format!("Hit {} of {total} for {}", index + 1, subject(kind, query))
}

/// Where the hit is: "· at 0x14000d3a1, line 8" (the line once the C
/// cites the address).
pub(super) fn place(address: u64, line: Option<usize>) -> String {
    match line {
        Some(line) => format!("· at 0x{address:x}, line {line}"),
        None => format!("· at 0x{address:x}"),
    }
}

/// The bar of one function document.
pub struct HitBar {
    pub(super) search: WeakEntity<SearchTab>,
    pub(super) key: BinaryKey,
    pub(super) code: Entity<CodeView>,
    pub(super) kind: SearchKind,
    pub(super) query: String,
    /// The hit shown, among `total`.
    pub(super) index: usize,
    pub(super) total: usize,
    pub(super) address: u64,
    /// The hits of this function.
    pub(super) here: Vec<u64>,
    _subscription: Subscription,
}

impl HitBar {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        search: WeakEntity<SearchTab>,
        key: BinaryKey,
        code: Entity<CodeView>,
        kind: SearchKind,
        query: String,
        (index, total, address): (usize, usize, u64),
        here: Vec<u64>,
        cx: &mut Context<Self>,
    ) -> Self {
        // The line number follows the C as it loads; the lit lines follow
        // it themselves (they are kept by address).
        let subscription = cx.observe(&code, |_, _, cx| cx.notify());
        let this = Self { search, key, code, kind, query, index, total, address, here, _subscription: subscription };
        this.decorate(cx);
        this
    }

    /// Light the function's hit lines, the current one stronger.
    pub(super) fn decorate(&self, cx: &mut App) {
        let t = tokens(cx);
        let decorations = self
            .here
            .iter()
            .map(|&address| {
                let alpha = if address == self.address { 0x29 } else { 0x12 };
                Decoration::address(address).background(with_alpha(t.blue, alpha))
            })
            .collect();
        self.code.update(cx, |code, cx| code.set_decorations(Source::Search, decorations, cx));
    }

    /// The C's line that cites the hit, from 1.
    fn line(&self, cx: &App) -> Option<usize> {
        self.code.read(cx).lines().iter().position(|line| line.cites(self.address)).map(|ix| ix + 1)
    }

    fn step(&self, by: isize, cx: &mut App) {
        let (search, key) = (self.search.clone(), self.key);
        let _ = search.update(cx, |search, cx| search.go_relative(key, by, cx));
    }
}

impl Render for HitBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let button = |id: &'static str, icon: IconName, size: f32, label: &'static str, by: isize, cx: &mut Context<Self>| {
            div()
                .id(id)
                .control(accesskit::Role::Button, label, &t)
                .flex_none()
                .w(px(24.))
                .h(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x0f)))
                .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
                .on_click(cx.listener(move |this, _, _, cx| this.step(by, cx)))
        };
        h_flex()
            .id("binary-hitbar")
            .flex_none()
            .w_full()
            .h(px(30.))
            .pl(px(16.))
            .pr(px(12.))
            .gap(px(8.))
            .bg(with_alpha(t.blue, 0x0f))
            .border_b_1()
            .border_color(t.veil(0x0d))
            .font_family(t.ui_font.clone())
            .child(Icon::new(IconName::Search).flex_none().size(px(12.)).text_color(t.blue))
            .child(div().flex_none().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(headline(
                self.index,
                self.total,
                self.kind,
                &self.query,
            )))
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(t.text_muted)
                    .child(place(self.address, self.line(cx))),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(2.))
                    .child(button("binary-hitbar-previous", IconName::ChevronUp, 10., "Previous hit", -1, cx))
                    .child(button("binary-hitbar-next", IconName::ChevronDown, 13., "Next hit", 1, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_bar_says_which_hit_and_where() {
        assert_eq!(headline(0, 6, SearchKind::Constants, "0xfeff"), "Hit 1 of 6 for the constant 0xfeff");
        assert_eq!(headline(2, 3, SearchKind::Bytes, "48 8B ?? 24"), "Hit 3 of 3 for the bytes 48 8B ?? 24");
        assert_eq!(headline(0, 1, SearchKind::Text, "usage"), "Hit 1 of 1 for the text \"usage\"");
        assert_eq!(place(0x1000_23a1, Some(8)), "· at 0x100023a1, line 8");
        assert_eq!(place(0x1000_23a1, None), "· at 0x100023a1");
    }
}
