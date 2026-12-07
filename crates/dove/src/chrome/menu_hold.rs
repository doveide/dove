//! A trigger with both a hover card (a project pill's peek, a flight-bar
//! chip's tooltip) and a menu: opening the menu closes the card, and the
//! card stays away while the menu is open and, after it closes, for a
//! moment (the pointer may be on the trigger without the trigger knowing:
//! the menu covered it) and until the pointer has left the trigger.

use std::time::{Duration, Instant};

/// How long after its menu closes a trigger's card stays away, wherever
/// the pointer is.
pub const AFTER_CLOSE: Duration = Duration::from_millis(500);

/// One trigger's hold on its hover card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuHold {
    menu_open: bool,
    /// Held until the pointer leaves the trigger.
    held: bool,
    /// Held until then, after the menu closed.
    until: Option<Instant>,
    /// The pointer is over the trigger, as far as its hover says.
    over: bool,
    /// Bumped by each menu opened, so a menu replaced by the next one and
    /// closing late doesn't end the next one's hold.
    generation: u64,
}

impl MenuHold {
    /// The trigger's menu opened (the pointer is on the trigger that was
    /// pressed): the card closes and stays away. The menu's generation, for
    /// [`Self::closed`].
    pub fn opened(&mut self) -> u64 {
        self.generation += 1;
        self.menu_open = true;
        self.held = true;
        self.until = None;
        self.over = true;
        self.generation
    }

    /// Menu `generation` closed at `now`: unless another opened since, the
    /// card stays away for [`AFTER_CLOSE`], and until the pointer leaves the
    /// trigger when it is on it.
    pub fn closed(&mut self, generation: u64, now: Instant) {
        if generation != self.generation || !self.menu_open {
            return;
        }
        self.menu_open = false;
        self.until = Some(now + AFTER_CLOSE);
        if !self.over {
            self.held = false;
        }
    }

    /// The pointer entered (`true`) or left the trigger.
    pub fn hover(&mut self, over: bool) {
        self.over = over;
        if !over && !self.menu_open {
            self.held = false;
        }
    }

    #[cfg(test)]
    pub fn is_menu_open(&self) -> bool {
        self.menu_open
    }

    /// Whether the card may show at `now`.
    pub fn allows_card(&self, now: Instant) -> bool {
        !self.held && !self.menu_open && self.until.is_none_or(|until| now >= until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn opening_the_menu_closes_the_card_until_the_pointer_leaves_after_it() {
        let start = Instant::now();
        let later = start + AFTER_CLOSE * 4;
        let mut hold = MenuHold::default();
        hold.hover(true);
        assert!(hold.allows_card(start));
        let menu = hold.opened();
        assert!(!hold.allows_card(start));
        // Into the menu and back onto the trigger: still away.
        hold.hover(false);
        hold.hover(true);
        assert!(!hold.allows_card(later));
        // Closed with the pointer still on the trigger: away until it leaves,
        // however long that takes.
        hold.closed(menu, start);
        assert!(!hold.allows_card(later));
        hold.hover(true);
        assert!(!hold.allows_card(later));
        hold.hover(false);
        assert!(hold.allows_card(later));
    }

    #[test]
    fn a_menu_covering_its_trigger_still_keeps_the_card_away_a_moment_after() {
        let start = Instant::now();
        let mut hold = MenuHold::default();
        let menu = hold.opened();
        // The menu opened over the trigger: the trigger reads unhovered.
        hold.hover(false);
        assert!(!hold.allows_card(start), "the menu is still open");
        hold.closed(menu, start);
        assert!(!hold.is_menu_open());
        // The pointer is on the trigger again the moment the menu goes.
        hold.hover(true);
        assert!(!hold.allows_card(start + AFTER_CLOSE / 2));
        assert!(hold.allows_card(start + AFTER_CLOSE));
    }

    #[test]
    fn a_replaced_menu_closing_late_keeps_the_new_ones_hold() {
        let start = Instant::now();
        let later = start + AFTER_CLOSE * 4;
        let mut hold = MenuHold::default();
        let first = hold.opened();
        let second = hold.opened();
        hold.hover(false);
        hold.closed(first, start);
        assert!(hold.is_menu_open());
        assert!(!hold.allows_card(later));
        hold.closed(second, start);
        assert!(hold.allows_card(later));
    }
}
