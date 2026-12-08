//! Keyboard reach ("Keyboard only, and screen readers"): every control is
//! a Tab stop, keyboard focus is always visible as a ring in the accent
//! colour, and a screen reader hears each control's name and role (GPUI's
//! accessibility tree, through AccessKit).

use gpui_kit::*;

use crate::theme::Tokens;

/// Whether Settings › Appearance › Accessibility asks for stronger focus
/// rings: 3 px, set off from what they ring by a gap of the window's
/// colour.
pub fn strong_rings() -> bool {
    crate::settings::store::get("appearance.strong_focus", None)
}

fn ring(color: Hsla, spread: f32) -> BoxShadow {
    BoxShadow { color, offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(spread), inset: false }
}

/// The ring drawn around whatever has keyboard focus: 2 px of the accent,
/// or 3 px with a 1 px gap under stronger rings.
pub fn focus_ring(t: &Tokens) -> Vec<BoxShadow> {
    if strong_rings() {
        vec![ring(t.accent, 4.), ring(t.chrome_bg, 1.)]
    } else {
        vec![ring(t.accent, 2.)]
    }
}

/// A control reachable from the keyboard: a Tab stop (Enter and Space
/// click it), ringed while keyboard focus is on it, named `label` with
/// `role` for screen readers.
pub trait Control: StatefulInteractiveElement + Styled + Sized {
    fn control(self, role: accesskit::Role, label: impl Into<SharedString>, t: &Tokens) -> Self {
        let ring = focus_ring(t);
        self.tab_index(0).role(role).aria_label(label).focus_visible(move |style| style.shadow(ring))
    }
}

impl<E: StatefulInteractiveElement + Styled> Control for E {}
