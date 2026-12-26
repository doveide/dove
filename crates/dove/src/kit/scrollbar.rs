//! The vertical scrollbar of a page that scrolls ([`scrollbar`]): the chat
//! and Settings.

use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle, ScrollbarMode, ScrollbarThumbStyle};
use gpui_kit::*;

use crate::theme::Tokens;

/// The room the bar takes at the right edge, and its thumb.
const TRACK_WIDTH: Pixels = px(10.);
const THUMB_WIDTH: Pixels = px(6.);

/// The thumb at rest, under the pointer and dragged. Text colours, not
/// border ones: a border's faint line is lost on the page it scrolls.
fn thumb_colors(t: &Tokens) -> [Hsla; 3] {
    [t.text_faint, t.text_muted, t.text_secondary]
}

/// A scrollbar over the right edge of what `handle` scrolls, there for as
/// long as that doesn't fit. It is laid over its parent, which is
/// `relative` and as big as the scrolled element, and takes no room.
pub fn scrollbar(id: impl Into<ElementId>, handle: &(impl ScrollbarHandle + Clone), t: &Tokens) -> impl IntoElement {
    let [rest, hover, active] = thumb_colors(t);
    let thumb = |bg: Hsla| {
        move |style: ScrollbarThumbStyle| style.bg(bg).width(THUMB_WIDTH).inset((TRACK_WIDTH - THUMB_WIDTH) / 2.).radius(THUMB_WIDTH / 2.)
    };
    let bar = Scrollbar::vertical(handle).id(id).mode(ScrollbarMode::Always).styles(|styles| {
        styles
            .track(|style| style.width(TRACK_WIDTH))
            .track_hover(|style| style.width(TRACK_WIDTH))
            .track_active(|style| style.width(TRACK_WIDTH))
            .thumb(thumb(rest))
            .thumb_hover(thumb(hover))
            .thumb_active(thumb(active))
    });
    div().absolute().top_0().left_0().size_full().child(bar)
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn the_thumb_stands_out_from_the_page() {
        for t in [Tokens::dark(), Tokens::light()] {
            let page = crate::types_compat::hsla_from_gpui(t.panel_bg).to_rgba();
            let contrast = thumb_colors(&t).map(|thumb| {
                assert_eq!(thumb.a, 1., "a see-through thumb is fainter than its colour");
                page.contrast_ratio(crate::types_compat::hsla_from_gpui(thumb).to_rgba())
            });
            assert!(contrast[0] >= 2.5, "the thumb is hard to see: {contrast:?}");
            assert!(contrast[0] < contrast[1] && contrast[1] < contrast[2], "it answers the pointer: {contrast:?}");
        }
    }
}
