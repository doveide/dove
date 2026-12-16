//! The sidebar's dropdowns (state 14, "Filter the function list"): a
//! raised card of 26px rows, each a check column, a label and a count at
//! the right; the row under the pointer or the keys is filled blue with
//! white ink. The list header's ⌄, the binary picker, Known ⌄ and the
//! search scope open one. Keys: ↑↓ move, Enter chooses, Escape closes.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{Tokens, tokens, with_alpha};

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// The design's row and separator heights, and the card's padding.
const ROW: f32 = 26.;
const SEPARATOR: f32 = 9.;
const PAD: f32 = 5.;
/// Room kept between a dropdown and the window's edges.
const MARGIN: f32 = 12.;

/// One entry of a dropdown.
#[derive(Clone)]
pub enum Item {
    Row { label: SharedString, count: Option<SharedString>, checked: bool, on_select: Option<Handler> },
    Separator,
}

impl Item {
    pub fn new(label: impl Into<SharedString>) -> Item {
        Item::Row { label: label.into(), count: None, checked: false, on_select: None }
    }

    /// A count or a short fact at the row's right ("522", "PE · x64").
    pub fn count(mut self, value: impl Into<SharedString>) -> Item {
        if let Item::Row { count, .. } = &mut self {
            *count = Some(value.into());
        }
        self
    }

    /// The check before the label: the current choice.
    pub fn checked(mut self, value: bool) -> Item {
        if let Item::Row { checked, .. } = &mut self {
            *checked = value;
        }
        self
    }

    pub fn on_select(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Item {
        if let Item::Row { on_select, .. } = &mut self {
            *on_select = Some(Rc::new(handler));
        }
        self
    }

    fn is_row(&self) -> bool {
        matches!(self, Item::Row { .. })
    }
}

pub enum DropdownEvent {
    Dismissed,
}

/// An open dropdown. Its owner keeps the entity, draws it with
/// [`overlay`] and drops it on [`DropdownEvent::Dismissed`].
pub struct Dropdown {
    items: Vec<Item>,
    width: f32,
    position: Point<Pixels>,
    highlighted: Option<usize>,
    focus_handle: FocusHandle,
    previous: Option<FocusHandle>,
}

impl EventEmitter<DropdownEvent> for Dropdown {}

impl Focusable for Dropdown {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Dropdown {
    /// A dropdown `width` wide whose top left corner is at `position`; the
    /// checked row starts highlighted. It takes the keys.
    pub fn new(items: Vec<Item>, width: f32, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let previous = window.focused(cx);
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let highlighted = items.iter().position(|item| matches!(item, Item::Row { checked: true, .. }));
        Self { items, width, position, highlighted, focus_handle, previous }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_handle.contains_focused(window, cx)
            && let Some(previous) = &self.previous
        {
            previous.focus(window, cx);
        }
        cx.emit(DropdownEvent::Dismissed);
    }

    fn choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Item::Row { on_select, .. }) = self.items.get(ix) else {
            return;
        };
        let handler = on_select.clone();
        self.dismiss(window, cx);
        if let Some(handler) = handler {
            window.defer(cx, move |window, cx| handler(window, cx));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let step: isize = match event.keystroke.key.as_str() {
            "up" => -1,
            "down" => 1,
            "enter" | "space" => {
                if let Some(ix) = self.highlighted {
                    self.choose(ix, window, cx);
                }
                cx.stop_propagation();
                return;
            }
            "escape" => {
                self.dismiss(window, cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        self.highlighted = next_row(&self.items, self.highlighted, step);
        cx.stop_propagation();
        cx.notify();
    }

    fn render_row(&self, ix: usize, item: &Item, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Item::Row { label, count, checked, .. } = item else {
            return div()
                .flex_none()
                .h(px(SEPARATOR))
                .px(px(6.))
                .flex()
                .items_center()
                .child(div().w_full().h(px(1.)).bg(t.veil(0x14)))
                .into_any_element();
        };
        let highlighted = self.highlighted == Some(ix);
        let white = gpui_kit::white();
        div()
            .id(("binary-dropdown-row", ix))
            .role(accesskit::Role::MenuItemCheckBox)
            .aria_label(label.clone())
            .aria_selected(highlighted)
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(px(ROW))
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(highlighted, |this| this.bg(t.blue))
            .child(div().flex_none().w(px(13.)).when(*checked, |this| {
                this.child(Icon::new(IconName::Check).size(px(12.)).text_color(if highlighted { white } else { t.text }))
            }))
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .line_height(px(15.))
                    .text_color(if highlighted { white } else { t.text })
                    .child(label.clone()),
            )
            .child(div().flex_1())
            .children(count.clone().map(|count| {
                div()
                    .flex_none()
                    .text_size(px(11.5))
                    .line_height(px(14.))
                    .text_color(if highlighted { with_alpha(white, 0xcc) } else { t.text_muted })
                    .child(count)
            }))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.highlighted = Some(ix);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.choose(ix, window, cx);
            }))
            .into_any_element()
    }
}

/// The next row from `from` in `step`'s direction, wrapping.
fn next_row(items: &[Item], from: Option<usize>, step: isize) -> Option<usize> {
    let len = items.len() as isize;
    if len == 0 {
        return None;
    }
    let mut ix = match from {
        Some(ix) => ix as isize,
        None if step > 0 => -1,
        None => len,
    };
    for _ in 0..len {
        ix = (ix + step).rem_euclid(len);
        if items[ix as usize].is_row() {
            return Some(ix as usize);
        }
    }
    None
}

impl Render for Dropdown {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let rows: Vec<AnyElement> = self.items.clone().iter().enumerate().map(|(ix, item)| self.render_row(ix, item, &t, cx)).collect();
        v_flex_card(&t)
            .id("binary-dropdown")
            .role(accesskit::Role::Menu)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .w(px(self.width))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| this.dismiss(window, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(rows)
    }
}

/// The card: `#2C2C2E`, a 0.12 white ring, radius 10, `0 12 32` shadow.
fn v_flex_card(t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .p(px(PAD))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.veil(0x1f))
        .rounded(px(10.))
        .shadow(vec![t.drop_shadow(12., 32., 0xb0)])
        .font_family(t.ui_font.clone())
}

/// Draw `dropdown` where it opened, above everything else in the window.
pub fn overlay(dropdown: &Entity<Dropdown>, cx: &App) -> impl IntoElement {
    let position = dropdown.read(cx).position;
    deferred(anchored().position(position).snap_to_window_with_margin(px(MARGIN)).child(dropdown.clone())).with_priority(2)
}

/// An open dropdown and its dismissal subscription, as a view keeps it.
pub type Open = Option<(Entity<Dropdown>, Subscription)>;

/// Open a dropdown in `slot` of the view `cx` belongs to; it is dropped
/// when it closes.
pub fn open<V: 'static>(
    slot: impl Fn(&mut V) -> &mut Open + 'static,
    items: Vec<Item>,
    width: f32,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> (Entity<Dropdown>, Subscription) {
    let dropdown = cx.new(|cx| Dropdown::new(items, width, position, window, cx));
    let subscription = cx.subscribe(&dropdown, move |view, _, _: &DropdownEvent, cx| {
        *slot(view) = None;
        cx.notify();
    });
    (dropdown, subscription)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_keys_skip_separators_and_wrap() {
        let items = vec![Item::new("All functions"), Item::Separator, Item::new("Partial"), Item::new("Bookmarked")];
        assert_eq!(next_row(&items, Some(0), 1), Some(2));
        assert_eq!(next_row(&items, Some(3), 1), Some(0));
        assert_eq!(next_row(&items, Some(2), -1), Some(0));
        assert_eq!(next_row(&items, None, -1), Some(3));
    }
}
