//! The skin's menus (a tab's right-click menu, Split ▾, ⋯, the bottom
//! panel's +, the terminal's right-click) drawn as the design's [`Menu`]:
//! one open at a time per bar, kept in the window's state for that bar and
//! drawn over everything.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui_kit::*;

use crate::kit::{Menu, MenuEvent, MenuItem};

/// The menu a bar has open, with what opened it (`tag`), so its button
/// shows pressed, and where each button that opens one was drawn.
#[derive(Default)]
pub(crate) struct MenuSlot {
    open: Option<(u64, Entity<Menu>, Subscription)>,
    triggers: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>,
}

/// The menu slot of the bar `key`.
pub(crate) fn slot(key: ElementId, window: &mut Window, cx: &mut App) -> Entity<MenuSlot> {
    window.use_keyed_state(key, cx, |_, _| MenuSlot::default())
}

/// Open `items` with its `anchor` corner at `position`, `width` wide,
/// replacing whatever menu the slot had open.
#[allow(clippy::too_many_arguments)] // why: a menu is its slot, what opened it, its rows and where and how wide it sits.
pub(crate) fn open(
    slot: &Entity<MenuSlot>,
    tag: u64,
    items: Vec<MenuItem>,
    position: Point<Pixels>,
    anchor: Anchor,
    width: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let menu = cx.new(|cx| Menu::new(items, position, anchor, window, cx).width(width));
    let weak = slot.downgrade();
    let subscription = cx.subscribe(&menu, move |menu, event: &MenuEvent, cx| {
        if matches!(event, MenuEvent::Dismissed) {
            let _ = weak.update(cx, |slot, cx| {
                // A newer menu may have taken the slot already.
                if slot.open.as_ref().is_some_and(|(_, open, _)| *open == menu) {
                    slot.open = None;
                    cx.notify();
                }
            });
        }
    });
    slot.update(cx, |slot, cx| {
        slot.open = Some((tag, menu, subscription));
        cx.notify();
    });
}

/// Whether the menu `tag` opened is showing.
pub(crate) fn is_open(slot: &Entity<MenuSlot>, tag: u64, cx: &App) -> bool {
    slot.read(cx).open.as_ref().is_some_and(|(open, _, _)| *open == tag)
}

/// The open menu, drawn over the window.
pub(crate) fn overlay(slot: &Entity<MenuSlot>, cx: &App) -> Option<AnyElement> {
    slot.read(cx).open.as_ref().map(|(_, menu, _)| crate::kit::menu_overlay(menu, cx).into_any_element())
}

/// `item` with its keys at the right, when the action has any.
pub(crate) fn with_keys(item: MenuItem, keys: Option<SharedString>) -> MenuItem {
    match keys {
        Some(keys) => item.kbd(keys),
        None => item,
    }
}

/// Laid over the button `tag` names: records where it is drawn, for the
/// menu that hangs from it.
pub(crate) fn probe(slot: &Entity<MenuSlot>, tag: u64, cx: &App) -> impl IntoElement {
    let triggers = slot.read(cx).triggers.clone();
    canvas(
        move |bounds, _, _| {
            triggers.borrow_mut().insert(tag, bounds);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// Where the button `tag` was drawn last.
pub(crate) fn trigger(slot: &Entity<MenuSlot>, tag: u64, cx: &App) -> Bounds<Pixels> {
    slot.read(cx).triggers.borrow().get(&tag).copied().unwrap_or_default()
}
