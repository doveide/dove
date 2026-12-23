//! A status bar item of a feature outside the design (a Live Share session,
//! a remote host), drawn like the bar's own: 22px tall, hover lifting it a
//! little, the 6px either side taken back by the margin so its text lines
//! up with its neighbours'.

use gpui_kit::*;

use crate::theme::Tokens;

/// An empty clickable item; add its dot, icon and text in secondary ink.
pub fn status_item(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    let hover = t.surface_hover;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(22.))
        .px(px(6.))
        .mx(px(-6.))
        .rounded(px(5.))
        .text_color(t.text_secondary)
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}
