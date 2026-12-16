//! The bookmarks list (state 23, Ctrl Shift D): every bookmark of the
//! active binary with its address, the function holding it, what it says
//! and who made it (you, or the agent, whose mark is pink). Picking one
//! goes there; Esc closes it.
//!
//! The Binary view shows it over its centre while [`crate::binary::ShowBookmarks`]
//! has it open: [`BookmarksList::new`], then render the entity; it emits
//! [`DismissEvent`] when it closes (Esc, or after going to a bookmark).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Bookmark, Learn};
use crate::{
    binary::session::{BinaryKey, BinarySession, Target},
    kit::Control as _,
    theme::tokens,
};

/// The card's width (the design's cell).
const WIDTH: f32 = 480.;
/// How far below the window's top the card opens: under the top bar and
/// the editor tabs.
const TOP: f32 = 96.;

/// The open list of each session, and the focus it took (given back when
/// it closes: the keys go back to the code you were reading).
#[derive(Default)]
struct Open(Vec<(WeakEntity<BinarySession>, Entity<BookmarksList>, Subscription, Option<FocusHandle>)>);

impl Global for Open {}

/// Open the list of `session`'s active binary ([`crate::binary::ShowBookmarks`]),
/// or close it when open.
pub fn toggle(session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) {
    let open = cx.default_global::<Open>();
    open.0.retain(|(known, ..)| known.upgrade().is_some());
    if let Some(ix) = open.0.iter().position(|(known, ..)| known.entity_id() == session.entity_id()) {
        let (_, _, _, previous) = open.0.remove(ix);
        if let Some(previous) = previous {
            previous.focus(window, cx);
        }
        return;
    }
    let Some(key) = session.read(cx).active_key() else { return };
    let list = cx.new(|cx| BookmarksList::new(session, key, cx));
    let id = session.entity_id();
    let previous = window.focused(cx);
    let window_handle = window.window_handle();
    let closed = cx.subscribe(&list, move |_, _: &DismissEvent, cx| {
        let open = &mut cx.default_global::<Open>().0;
        let previous = open.iter().position(|(known, ..)| known.entity_id() == id).and_then(|ix| open.remove(ix).3);
        if let Some(previous) = previous {
            let _ = window_handle.update(cx, |_, window, cx| previous.focus(window, cx));
        }
        cx.refresh_windows();
    });
    list.read(cx).focus_handle.clone().focus(window, cx);
    cx.default_global::<Open>().0.push((session.downgrade(), list, closed, previous));
}

/// The open list of `session`, over the window's centre.
pub fn overlay(session: &Entity<BinarySession>, cx: &App) -> Option<AnyElement> {
    let (_, list, ..) = cx.try_global::<Open>()?.0.iter().find(|(known, ..)| known.entity_id() == session.entity_id())?;
    Some(
        deferred(div().absolute().top(px(TOP)).left_0().right_0().flex().justify_center().child(list.clone()))
            .with_priority(1)
            .into_any_element(),
    )
}

pub struct BookmarksList {
    learn: Entity<Learn>,
    session: WeakEntity<BinarySession>,
    key: BinaryKey,
    selected: usize,
    /// The arrows moved the selection: it shows (until then every row
    /// looks alike, as the design draws them).
    keyed: bool,
    focus_handle: FocusHandle,
    _observe: Subscription,
}

impl EventEmitter<DismissEvent> for BookmarksList {}

impl Focusable for BookmarksList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BookmarksList {
    /// The list of `key`'s bookmarks (the active binary).
    pub fn new(session: &Entity<BinarySession>, key: BinaryKey, cx: &mut Context<Self>) -> Self {
        let learn = Learn::of(session, cx);
        let observe = cx.observe(&learn, |_, _, cx| cx.notify());
        Self { learn, session: session.downgrade(), key, selected: 0, keyed: false, focus_handle: cx.focus_handle(), _observe: observe }
    }

    fn go(&mut self, bookmark: &Bookmark, cx: &mut Context<Self>) {
        if let Some(session) = self.session.upgrade() {
            let target = Target { function: None, address: Some(bookmark.address) };
            session.update(cx, |session, cx| session.show(self.key, target, cx)).detach();
        }
        cx.emit(DismissEvent);
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let count = self.learn.read(cx).bookmarks(self.key).len();
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(DismissEvent),
            "down" if count > 0 => {
                self.selected = if self.keyed { (self.selected + 1) % count } else { 0 };
                self.keyed = true;
            }
            "up" if count > 0 => {
                self.selected = if self.keyed { (self.selected + count - 1) % count } else { count - 1 };
                self.keyed = true;
            }
            "enter" => {
                if let Some(bookmark) = self.learn.read(cx).bookmarks(self.key).get(self.selected).cloned() {
                    self.go(&bookmark, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for BookmarksList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let bookmarks = self.learn.read(cx).bookmarks(self.key);
        self.selected = self.selected.min(bookmarks.len().saturating_sub(1));
        let count = match crate::palette::keys_for(&crate::binary::ShowBookmarks, cx) {
            Some(keys) => format!("{} · {keys}", bookmarks.len()),
            None => bookmarks.len().to_string(),
        };
        let mut list = div().flex().flex_col().w_full().gap(px(6.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pt(px(0.))
                .px(px(2.))
                .pb(px(4.))
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Bookmarks"))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(count)),
        );
        for (ix, bookmark) in bookmarks.iter().enumerate() {
            let selected = self.keyed && ix == self.selected;
            let mark = if bookmark.by == dove_binary::wire::annotations::By::Agent { t.pink } else { t.blue };
            let address = dove_binary::wire::hex(bookmark.address);
            let go = bookmark.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("bookmark:{address}")))
                    .control(accesskit::Role::ListItem, format!("Go to {address}"), &t)
                    .aria_selected(selected)
                    .flex()
                    .items_center()
                    .w_full()
                    .gap(px(9.))
                    .py(px(7.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(if selected { t.veil(0x0f) } else { t.veil(0x08) })
                    .cursor_pointer()
                    .hover(|this| this.bg(t.veil(0x0f)))
                    .on_click(cx.listener(move |this, _, _, cx| this.go(&go, cx)))
                    .child(Icon::new(IconName::Bookmark).size(px(13.)).text_color(mark))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.blue).child(address))
                                    .when_some(bookmark.function_name.clone(), |this, name| {
                                        this.child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(name))
                                    }),
                            )
                            .when(!bookmark.label.is_empty(), |this| {
                                this.child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(bookmark.label.clone()))
                            }),
                    )
                    .child(div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(bookmark.who.clone())),
            );
        }
        if bookmarks.is_empty() {
            let empty = match crate::palette::keys_for(&crate::binary::learn::ToggleBookmark, cx) {
                Some(keys) => format!("No bookmarks yet. {keys} bookmarks the place you are at."),
                None => "No bookmarks yet.".to_owned(),
            };
            list = list.child(div().px(px(2.)).text_size(px(12.)).text_color(t.text_muted).child(empty));
        }
        list = list.child(
            div()
                .w_full()
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(t.text_muted)
                .child("Bookmarks are notes too: they show in Changes and travel with the names file."),
        );
        div()
            .id("binary-bookmarks")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .w(px(WIDTH))
            .flex()
            .flex_col()
            .p(px(16.))
            .rounded(px(10.))
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.veil(0x12))
            .shadow(vec![t.popover_shadow.clone()])
            .child(list)
    }
}
