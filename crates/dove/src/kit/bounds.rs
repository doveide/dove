//! Paint-time bounds for anchored UI.

use std::{cell::Cell, rc::Rc};

use gpui_kit::*;

pub(crate) type BoundsSlot = Rc<Cell<Option<Bounds<Pixels>>>>;

/// Records the bounds its parent was laid out at into `slot` (the parent must
/// be `relative`), and asks for another frame when they changed so elements
/// positioned from them (sliding highlights) catch up. `slot` must outlive
/// the frame: one made anew each render always reads as changed, and the
/// window then redraws without end.
pub(crate) fn bounds_probe(slot: BoundsSlot) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            if slot.get() != Some(bounds) {
                slot.set(Some(bounds));
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}
