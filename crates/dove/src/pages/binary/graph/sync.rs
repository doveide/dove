//! The C beside the graph (frame A5): its bar says which lines the
//! selected block is ("Follows the graph: block 1 is lines 4–10") and
//! turns the lines' addresses on and off; the lines themselves light up
//! through the C view's decorations.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::GraphView;
use crate::{
    pages::binary::{ContextBar, FunctionDocument},
    theme::tokens,
};

/// Join `copy` (the function's C, split beside its graph) to `graph`: the
/// C follows the selected block and a line's click selects its block.
/// The bar to set on the copy's panel.
pub fn link(graph: &Entity<GraphView>, copy: &Entity<FunctionDocument>, _: &mut Window, cx: &mut App) -> ContextBar {
    let code = copy.read(cx).code().clone();
    graph.update(cx, |graph, cx| graph.link_code(&code, cx));
    let graph = graph.clone();
    let bar = cx.new(|cx| SyncBar::new(graph, cx));
    ContextBar { view: bar.into(), replaces_breadcrumb: true }
}

pub struct SyncBar {
    graph: Entity<GraphView>,
    addresses: bool,
    _subscription: Subscription,
}

impl SyncBar {
    fn new(graph: Entity<GraphView>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&graph, |_, _, cx| cx.notify());
        Self { graph, addresses: false, _subscription: subscription }
    }
}

impl Render for SyncBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let words = self.graph.read(cx).sync_words();
        let on = self.addresses;
        h_flex()
            .id("binary-graph-sync")
            .flex_none()
            .w_full()
            .h(px(40.))
            .gap(px(8.))
            .pl(px(14.))
            .pr(px(12.))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(Icon::new(IconName::Link).size(px(13.)).text_color(t.blue))
            .children(words.map(|words| {
                div().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(12.)).text_color(t.text_secondary).child(words)
            }))
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child("Addresses"))
            .child(
                h_flex()
                    .id("binary-graph-addresses")
                    .flex_none()
                    .w(px(26.))
                    .h(px(15.))
                    .p(px(2.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .role(accesskit::Role::Switch)
                    .aria_label("Addresses")
                    .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
                    .bg(if on { t.blue } else { t.veil(0x24) })
                    .when(on, |track| track.justify_end())
                    .child(div().size(px(11.)).rounded_full().bg(if on { gpui_kit::white() } else { t.text_secondary }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.addresses = !this.addresses;
                        let on = this.addresses;
                        this.graph.update(cx, |graph, cx| graph.show_addresses(on, cx));
                        cx.notify();
                    })),
            )
    }
}
