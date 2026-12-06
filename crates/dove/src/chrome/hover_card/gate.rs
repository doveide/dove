//! When the hover card may open, and when one that is open must close.
//!
//! The card answers a pointer resting on a name; everything else comes
//! first. It opens only while nothing else is open (a menu, the references
//! list, quick fixes, a completion list, a sheet), and it goes as soon as
//! the pointer or a key moves on: the pointer off the symbol and the card,
//! a press or a turn of the wheel outside the card, any key. A hover still
//! on its way (the wait, the server's answer) is given up the same way.
//! One card stays through keys: a variable's value while the debugger is
//! paused, through the keys that step, so the value can be watched.

use gpui_kit::{Bounds, Pixels, Point, point};

/// What else is open in the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Others {
    /// A menu: the right-click menu, a dropdown.
    pub menu: bool,
    /// A popover of a pane, this card's or the one beside it: the
    /// references list, quick fixes, rename, the breakpoint editor.
    pub popover: bool,
    /// An editor's own list: completion, code actions.
    pub list: bool,
    /// A sheet or popover of the window: the flight sheet, a path popover,
    /// the dock menu, settings.
    pub overlay: bool,
}

/// Whether the card may open, or stay open: only while nothing else is.
pub(super) fn may_open(others: Others) -> bool {
    !(others.menu || others.popover || others.list || others.overlay)
}

/// A key going down, wherever the focus is.
#[derive(Clone, Copy, Debug)]
pub(super) struct Key<'a> {
    /// As GPUI names it: "down", "f10", "a", and "shift" for a modifier
    /// pressed and released alone.
    pub key: &'a str,
    /// It steps or continues the paused program (F10, F11, F5 and what
    /// the keymap in use binds instead).
    pub steps: bool,
}

/// Whether `key` closes the card, or gives up the hover still on its way:
/// every key does. A modifier alone is not a key yet (Ctrl held for a
/// Ctrl+click), and the card showing a variable's value in the paused
/// debugger stays through the keys that step: it shows the value after
/// the step.
pub(super) fn key_closes(key: Key, showing_value: bool) -> bool {
    let modifier = matches!(key.key, "shift" | "control" | "alt" | "platform" | "function");
    !modifier && !(key.steps && showing_value)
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

/// Whether `to` is between the symbol and the card: straight under (or
/// over) the symbol as far as the card's edge, or on a straight path from
/// `from` to some point of that edge (inside the triangle those make).
/// Along the symbol's own line, towards other code, is neither.
pub(super) fn on_the_way(from: Point<Pixels>, to: Point<Pixels>, symbol: Bounds<Pixels>, card: Bounds<Pixels>) -> bool {
    let (edge, gap) = if card.top() >= symbol.bottom() {
        (card.top(), symbol.bottom()..=card.top())
    } else if card.bottom() <= symbol.top() {
        (card.bottom(), card.bottom()..=symbol.top())
    } else {
        // The card is over its symbol: nothing lies between them.
        return false;
    };
    let straight = to.x >= symbol.left() && to.x < symbol.right() && gap.contains(&to.y);
    straight || in_triangle(to, from, point(card.left(), edge), point(card.right(), edge))
}

/// Where the pointer last was on the symbol, as the pointer moves and as
/// the card is drawn again: `pointer` while it is on the symbol, else the
/// point `before` as long as that is on this symbol (another symbol has
/// none yet).
pub(super) fn last_on_symbol(before: Option<Point<Pixels>>, pointer: Point<Pixels>, symbol: Bounds<Pixels>) -> Option<Point<Pixels>> {
    if symbol.contains(&pointer) { Some(pointer) } else { before.filter(|at| symbol.contains(at)) }
}

/// Where the pointer left the symbol from: where it last was on it, or
/// the symbol's middle when it never was (the server named a wider symbol
/// than the word under the pointer).
pub(super) fn left_from(last: Option<Point<Pixels>>, symbol: Bounds<Pixels>) -> Point<Pixels> {
    last.unwrap_or_else(|| symbol.center())
}

/// Whether a move to `to` is kept from the editor: on the way between the
/// symbol and the card, the editor would hover what is under the pointer
/// there and replace the card being reached for.
pub(super) fn held_off(from: Point<Pixels>, to: Point<Pixels>, symbol: Bounds<Pixels>, card: Bounds<Pixels>) -> bool {
    !symbol.contains(&to) && !card.contains(&to) && on_the_way(from, to, symbol, card)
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
            assert!(key_closes(Key { key, steps: false }, false), "{key}");
        }
        for key in ["shift", "control", "alt", "platform", "function"] {
            assert!(!key_closes(Key { key, steps: false }, false), "{key}");
        }
        // A key that steps the debugger is a key like any other to a card
        // that shows no value.
        assert!(key_closes(Key { key: "f10", steps: true }, false));
    }

    #[test]
    fn the_debugger_value_stays_through_the_keys_that_step() {
        for key in ["f10", "f11", "f5", "f8"] {
            assert!(!key_closes(Key { key, steps: true }, true), "{key}");
        }
        // Esc, typing and moving the caret close it like any card.
        for key in ["escape", "a", "down", "f12"] {
            assert!(key_closes(Key { key, steps: false }, true), "{key}");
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
    fn a_symbol_wider_than_its_card_is_left_straight_down() {
        // A long diagnostic: 700px of a line, over a card of 460.
        let symbol = Bounds::new(at(390., 305.), size(px(700.), px(21.)));
        let card = Bounds::new(at(380., 330.), size(px(460.), px(190.)));
        let from = at(1000., 315.);
        // Down into the gap, right of the card's right edge.
        assert!(on_the_way(from, at(1000., 328.), symbol, card));
        assert!(!pointer_closes(Pointer::Moved { from, to: at(1000., 328.) }, symbol, card));
        // From there towards the card: inside the triangle.
        assert!(!pointer_closes(Pointer::Moved { from, to: at(920., 329.) }, symbol, card));
        // Past the card's edge, beside the card: moved on.
        assert!(pointer_closes(Pointer::Moved { from, to: at(1000., 340.) }, symbol, card));
        // Above its symbol the strip is the one over it.
        let card = Bounds::new(at(380., 111.), size(px(460.), px(190.)));
        assert!(!pointer_closes(Pointer::Moved { from, to: at(1000., 303.) }, symbol, card));
        assert!(pointer_closes(Pointer::Moved { from, to: at(1000., 290.) }, symbol, card));
    }

    #[test]
    fn the_last_point_on_the_symbol_follows_the_pointer_and_goes_with_the_symbol() {
        let (symbol, _) = drawn();
        let on = at(405., 315.);
        assert_eq!(last_on_symbol(None, on, symbol), Some(on));
        assert_eq!(last_on_symbol(Some(on), at(412., 320.), symbol), Some(at(412., 320.)));
        // Off the symbol: where it last was on it.
        assert_eq!(last_on_symbol(Some(on), at(600., 328.), symbol), Some(on));
        // Another symbol is drawn: the point on the old one says nothing.
        let other = Bounds::new(at(700., 305.), size(px(40.), px(21.)));
        assert_eq!(last_on_symbol(Some(on), at(600., 328.), other), None);
        assert_eq!(left_from(None, other), at(720., 315.5));
        assert_eq!(left_from(Some(on), symbol), on);
    }

    #[test]
    fn moves_on_the_way_are_kept_from_the_editor_and_no_others() {
        let (symbol, card) = drawn();
        let from = at(405., 315.);
        // In the gap and on the slant: the code there is not hovered.
        assert!(held_off(from, at(405., 328.), symbol, card));
        assert!(held_off(from, at(470., 318.), symbol, card));
        // On the symbol and on the card the move goes where it belongs,
        // and so does one that has moved on.
        assert!(!held_off(from, at(410., 315.), symbol, card));
        assert!(!held_off(from, at(500., 400.), symbol, card));
        assert!(!held_off(from, at(700., 315.), symbol, card));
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
