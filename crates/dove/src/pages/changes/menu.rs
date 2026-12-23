//! The page's menus and popovers: a right-clicked file, Commit's ▾, a
//! commit's ⋯, Give to an agent ›. One is open at a time, drawn above the
//! page at the point it was opened from, and gone on a click outside it.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ChangesPage;
use crate::{
    kit::Control as _,
    theme::{Tokens, tokens},
};

type Run = Box<dyn Fn(&mut ChangesPage, Point<Pixels>, &mut Window, &mut Context<ChangesPage>)>;

/// One row of a menu.
pub struct Item {
    icon: Option<(IconName, f32)>,
    label: SharedString,
    /// Quiet words after the label ("77ab0c3", "keeps the changes").
    note: Option<SharedString>,
    /// Its keys, right-aligned in mono ("Ctrl Enter", "⌘ ⏎").
    keys: Option<SharedString>,
    color: Option<fn(&Tokens) -> Hsla>,
    checked: bool,
    submenu: bool,
    run: Run,
}

impl Item {
    pub fn new(
        label: impl Into<SharedString>,
        run: impl Fn(&mut ChangesPage, Point<Pixels>, &mut Window, &mut Context<ChangesPage>) + 'static,
    ) -> Self {
        Self { icon: None, label: label.into(), note: None, keys: None, color: None, checked: false, submenu: false, run: Box::new(run) }
    }

    /// The design's icons differ in size (a 13px file, a 15px plus).
    pub fn icon(mut self, icon: IconName, size: f32) -> Self {
        self.icon = Some((icon, size));
        self
    }

    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn keys(mut self, keys: impl Into<SharedString>) -> Self {
        self.keys = Some(keys.into());
        self
    }

    /// Purple for an AI action, red for one that throws work away.
    pub fn color(mut self, color: fn(&Tokens) -> Hsla) -> Self {
        self.color = Some(color);
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn submenu(mut self) -> Self {
        self.submenu = true;
        self
    }
}

/// A row or the line between groups.
pub enum Row {
    Item(Item),
    Sep,
}

/// An open menu: what it holds and where.
pub struct Open {
    pub at: Point<Pixels>,
    pub width: f32,
    /// Whether rows leave room for an icon (the file menu) or not (Commit's).
    pub rows: Vec<Row>,
}

impl ChangesPage {
    /// Open `rows` as a menu `width` wide with its top left at `at`.
    pub(super) fn open_menu(&mut self, at: Point<Pixels>, width: f32, rows: Vec<Row>, cx: &mut Context<Self>) {
        self.menu = Some(Open { at, width, rows });
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn render_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.menu.as_ref()?;
        let t = tokens(cx);
        let (at, width) = (open.at, open.width);
        // In a menu with icons, a row without one keeps its words in line.
        let icons = open.rows.iter().any(|row| matches!(row, Row::Item(item) if item.icon.is_some()));
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .p(px(5.))
            .w(px(width))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(10.))
            .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)]);
        for (ix, row) in open.rows.iter().enumerate() {
            list = list.child(match row {
                Row::Sep => div().flex_none().py(px(4.)).px(px(6.)).child(div().h(px(1.)).bg(t.surface_active)).into_any_element(),
                Row::Item(item) => {
                    let color = item.color.map_or(t.text, |color| color(&t));
                    div()
                        .id(("changes-menu-item", ix))
                        .control(accesskit::Role::MenuItem, item.label.clone(), &t)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(9.))
                        .h(px(26.))
                        .px(px(9.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .text_size(px(12.5))
                        .text_color(color)
                        .when_some(item.icon, |this, (icon, size)| {
                            this.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .w(px(size))
                                    .justify_center()
                                    .child(Icon::new(icon).size(px(size)).text_color(color)),
                            )
                        })
                        .when(icons && item.icon.is_none(), |this| this.child(div().flex_none().w(px(14.))))
                        .child(div().flex_none().whitespace_nowrap().child(item.label.clone()))
                        .when_some(item.note.clone(), |this, note| {
                            this.child(div().flex_none().whitespace_nowrap().text_size(px(11.5)).text_color(t.text_muted).child(note))
                        })
                        .child(div().flex_1())
                        .when(item.checked, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.blue)))
                        .when_some(item.keys.clone(), |this, keys| {
                            this.child(
                                div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(keys),
                            )
                        })
                        .when(item.submenu, |this| this.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)))
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            let Some(open) = this.menu.take() else { return };
                            let Some(Row::Item(item)) = open.rows.get(ix) else { return };
                            let at = event.position();
                            (item.run)(this, at, window, cx);
                            cx.notify();
                        }))
                        .into_any_element()
                }
            });
        }
        Some(
            deferred(anchored().position(at).snap_to_window_with_margin(px(8.)).child(
                div().id("changes-menu").occlude().on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx))).child(list),
            ))
            .with_priority(1)
            .into_any_element(),
        )
    }
}
