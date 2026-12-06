//! When the hover card may open, and when one that is open must close.
//!
//! The card answers a pointer resting on a name; everything else comes
//! first. It opens only while nothing else is open (a menu, the references
//! list, quick fixes, a completion list, a sheet), and it goes as soon as
//! the pointer or a key moves on: the pointer off the symbol and the card,
//! a press or a turn of the wheel outside the card, any key.

use gpui_kit::{Bounds, Pixels, Point, point};

/// What else is open in the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Others {
    /// A menu: the right-click menu, a dropdown.
    pub menu: bool,
    /// One of the pane's popovers: the references list, quick fixes,
    /// rename.
    pub popover: bool,
    /// The editor's own list: completion, code actions.
    pub list: bool,
    /// A sheet or popover of the window: the flight sheet, a path popover,
    /// the dock menu, settings.
    pub overlay: bool,
}

/// Whether the card may open, or stay open: only while nothing else is.
pub(super) fn may_open(others: Others) -> bool {
    !(others.menu || others.popover || others.list || others.overlay)
}

/// Whether a key going down closes the card: every key does, wherever the
/// focus is. A modifier alone is not a key yet (Ctrl held for a
/// Ctrl+click).
pub(super) fn key_closes(key: &str) -> bool {
    !matches!(key, "shift" | "control" | "alt" | "platform" | "function")
}

/// What the pointer did while the card was open.
#[derive(Clone, Copy, Debug)]
pub(super) enum Pointer {
    /// It moved to `to`; `from` is where it last was on the symbol.
    Moved { from: Point<Pixels>, to: Point<Pixels> },
    /// A button went down here.
    Pressed(Point<Pixels>),
    /// The wheel turned by `by` with the pointer at `at`.
    Scrolled { at: Point<Pixels>, by: Point<Pixels> },
}

/// Whether what the pointer did closes the card drawn at `card` for the
/// symbol drawn at `symbol`.
///
/// The card stays while the pointer is on the symbol, on the card, or on
/// its way from one to the other; anywhere else it has moved on. A press
/// anywhere but on the card closes it, and so does the wheel there: it
/// moves the text away from under the pointer (a gesture's start or end,
/// which moves nothing, does not).
pub(super) fn pointer_closes(pointer: Pointer, symbol: Bounds<Pixels>, card: Bounds<Pixels>) -> bool {
    match pointer {
        Pointer::Pressed(at) => !card.contains(&at),
        Pointer::Scrolled { at, by } => by != Point::default() && !card.contains(&at),
        Pointer::Moved { from, to } => !(symbol.contains(&to) || card.contains(&to) || on_the_way(from, to, symbol, card)),
    }
}

/// Whether `to` is between the symbol and the card on a straight path from
/// `from` to some point of the card's near edge: inside the triangle those
/// make. Along the symbol's own line, towards other code, is outside it.
pub(super) fn on_the_way(from: Point<Pixels>, to: Point<Pixels>, symbol: Bounds<Pixels>, card: Bounds<Pixels>) -> bool {
    let edge = if card.top() >= symbol.bottom() {
        card.top()
    } else if card.bottom() <= symbol.top() {
        card.bottom()
    } else {
        // The card is over its symbol: nothing lies between them.
        return false;
    };
    in_triangle(to, from, point(card.left(), edge), point(card.right(), edge))
}

/// Whether `p` is inside the triangle `a`, `b`, `c` (its edges included).
fn in_triangle(p: Point<Pixels>, a: Point<Pixels>, b: Point<Pixels>, c: Point<Pixels>) -> bool {
    let side = |from: Point<Pixels>, to: Point<Pixels>| {
        (f32::from(to.x) - f32::from(from.x)) * (f32::from(p.y) - f32::from(from.y))
            - (f32::from(to.y) - f32::from(from.y)) * (f32::from(p.x) - f32::from(from.x))
    };
    let (ab, bc, ca) = (side(a, b), side(b, c), side(c, a));
    let negative = ab < 0. || bc < 0. || ca < 0.;
    let positive = ab > 0. || bc > 0. || ca > 0.;
    !(negative && positive)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::{px, size};

    use super::*;

    fn at(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    /// `BOOL` on a 21px line, and its card hanging 4px under it.
    fn drawn() -> (Bounds<Pixels>, Bounds<Pixels>) {
        let symbol = Bounds::new(at(390., 305.), size(px(30.), px(21.)));
        let card = Bounds::new(at(380., 330.), size(px(460.), px(190.)));
        (symbol, card)
    }

    #[test]
    fn the_card_opens_only_while_nothing_else_is_open() {
        assert!(may_open(Others::default()));
        // The right-click menu, the references list (or quick fixes, or
        // rename), a completion list, the flight sheet.
        for others in [
            Others { menu: true, ..Others::default() },
            Others { popover: true, ..Others::default() },
            Others { list: true, ..Others::default() },
            Others { overlay: true, ..Others::default() },
        ] {
            assert!(!may_open(others), "{others:?}");
        }
    }

    #[test]
    fn any_key_closes_the_card_a_modifier_alone_does_not() {
        for key in ["down", "enter", "escape", "a", "f12", "space", "backspace"] {
            assert!(key_closes(key), "{key}");
        }
        for modifier in ["shift", "control", "alt", "platform", "function"] {
            assert!(!key_closes(modifier), "{modifier}");
        }
    }

    #[test]
    fn the_card_stays_while_the_pointer_is_on_the_symbol_or_the_card() {
        let (symbol, card) = drawn();
        let from = at(405., 315.);
        for to in [at(392., 310.), at(418., 324.), at(400., 340.), at(830., 510.)] {
            assert!(!pointer_closes(Pointer::Moved { from, to }, symbol, card), "{to:?}");
        }
    }

    #[test]
    fn the_card_stays_on_the_way_from_the_symbol_to_the_card() {
        let (symbol, card) = drawn();
        let from = at(405., 315.);
        // Straight down through the gap, and on a slant to a button far
        // right in the card: off the symbol through its right edge.
        for to in [at(405., 328.), at(424., 317.), at(470., 318.), at(600., 325.)] {
            assert!(on_the_way(from, to, symbol, card), "{to:?}");
            assert!(!pointer_closes(Pointer::Moved { from, to }, symbol, card), "{to:?}");
        }
    }

    #[test]
    fn the_card_closes_when_the_pointer_moves_on() {
        let (symbol, card) = drawn();
        let from = at(405., 315.);
        // Along the line to the next words, up to the line above, left of
        // the card, and below it.
        for to in [at(450., 315.), at(700., 315.), at(405., 290.), at(360., 340.), at(500., 540.)] {
            assert!(pointer_closes(Pointer::Moved { from, to }, symbol, card), "{to:?}");
        }
    }

    #[test]
    fn a_card_above_its_symbol_keeps_the_way_up() {
        let symbol = Bounds::new(at(390., 805.), size(px(30.), px(21.)));
        let card = Bounds::new(at(380., 611.), size(px(460.), px(190.)));
        let from = at(405., 815.);
        assert!(!pointer_closes(Pointer::Moved { from, to: at(430., 803.) }, symbol, card));
        assert!(pointer_closes(Pointer::Moved { from, to: at(700., 815.) }, symbol, card));
        assert!(pointer_closes(Pointer::Moved { from, to: at(405., 840.) }, symbol, card));
    }

    #[test]
    fn a_card_over_its_symbol_has_no_way_between() {
        let symbol = Bounds::new(at(390., 20.), size(px(30.), px(21.)));
        let card = Bounds::new(at(380., 8.), size(px(460.), px(190.)));
        assert!(!on_the_way(at(405., 30.), at(300., 30.), symbol, card));
        assert!(pointer_closes(Pointer::Moved { from: at(405., 30.), to: at(300., 30.) }, symbol, card));
    }

    #[test]
    fn a_press_or_the_wheel_outside_the_card_closes_it() {
        let (symbol, card) = drawn();
        let by = at(0., -63.);
        // On the symbol too: a click there places the caret.
        for at in [at(405., 315.), at(700., 315.), at(100., 100.)] {
            assert!(pointer_closes(Pointer::Pressed(at), symbol, card), "{at:?}");
            assert!(pointer_closes(Pointer::Scrolled { at, by }, symbol, card), "{at:?}");
        }
        // On the card: its buttons, its documentation scrolling.
        assert!(!pointer_closes(Pointer::Pressed(at(500., 400.)), symbol, card));
        assert!(!pointer_closes(Pointer::Scrolled { at: at(500., 400.), by }, symbol, card));
        // Fingers resting on a touchpad scroll nothing.
        let still = Pointer::Scrolled { at: at(405., 315.), by: at(0., 0.) };
        assert!(!pointer_closes(still, symbol, card));
    }
}
