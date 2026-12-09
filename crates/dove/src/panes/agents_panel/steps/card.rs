//! Row `Row::Card`: a call its kind draws as a card of its own between the
//! logs ([`super::Kind::card`]), and the frame every such card shares
//! (cells "Tests", "Searched the web", "Fetched"…): [`shell`], its
//! [`header`] (icon, title, what it acted on in mono, a pill at the right),
//! a [`body`] under it and a [`footer`] strip ("HTML · HTTP 200 … Open
//! page →") with [`link`]s.

use dove_agents::Item;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use super::{At, Body, kind_of};
use crate::{
    kit::Control as _,
    panes::agents_panel::{
        chat::{From, Row},
        task_view::TaskView,
    },
    theme::Tokens,
};

impl TaskView {
    /// The card of item `item` of `from`'s transcript.
    pub(in crate::panes::agents_panel) fn render_card(&self, from: From, item: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let call = self.source(from, cx).and_then(|source| match source.read(cx).items().get(item) {
            Some(Item::Tool(call)) => Some(call.clone()),
            _ => None,
        });
        let Some(call) = call else { return div().into_any_element() };
        let body = Body { at: At { from, item }, indent: 0., view: self, t };
        kind_of(&call).card(&call, &body, cx).unwrap_or_else(|| div().into_any_element())
    }

    /// Open card `item` of `from`'s transcript (it shows more: a fetched
    /// page's extract), or fold it; [`Body::view`]'s `open_steps` says
    /// which are open.
    pub(super) fn toggle_card(&mut self, from: From, item: usize, cx: &mut Context<Self>) {
        if !self.open_steps.remove(&(from, item)) {
            self.open_steps.insert((from, item));
        }
        let row = self.rows.iter().position(|row| *row == Row::Card { from, item });
        if let Some(row) = row {
            self.list.remeasure_items(row..row + 1);
        }
        cx.notify();
    }
}

/// The card's box: a faint fill, a hairline border, 8 px corners; its
/// header, body and footer go in it.
pub(super) fn shell(t: &Tokens) -> Div {
    v_flex().w_full().rounded(px(8.)).overflow_hidden().bg(t.veil(0x08)).border_1().border_color(t.veil(0x14))
}

/// "⊕ Searched the web  query … (4 sources)": its icon, title, what it
/// acted on in mono (cut short) and a pill (or anything) at the right.
pub(super) fn header(
    icon: IconName,
    title: impl Into<SharedString>,
    object: Option<SharedString>,
    end: Option<AnyElement>,
    t: &Tokens,
) -> Div {
    header_tinted(icon, t.text_secondary, title, object, end, t)
}

/// [`header`] with its icon in `color` (a red alert, a green check).
pub(super) fn header_tinted(
    icon: IconName,
    color: Hsla,
    title: impl Into<SharedString>,
    object: Option<SharedString>,
    end: Option<AnyElement>,
    t: &Tokens,
) -> Div {
    h_flex()
        .w_full()
        .gap(px(7.))
        .px(px(9.))
        .py(px(7.))
        .child(Icon::new(icon).size(px(15.)).text_color(color))
        .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.into()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_muted)
                .children(object),
        )
        .children(end)
}

/// What goes under the header, lined up with its title's left edge.
pub(super) fn body() -> Div {
    v_flex().w_full().gap(px(6.)).px(px(9.)).pb(px(9.))
}

/// The strip at the card's foot: a muted note at the left, links at the
/// right.
pub(super) fn footer(note: Option<SharedString>, links: Vec<AnyElement>, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(12.))
        .px(px(9.))
        .py(px(6.))
        .bg(t.shade(0x24))
        .border_t_1()
        .border_color(t.veil(0x0f))
        .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.text_muted).children(note))
        .children(links)
}

/// A blue link of a card ("Open page →"), a Tab stop; the caller adds
/// its `on_click`.
pub(super) fn link(id: SharedString, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .control(accesskit::Role::Link, label.clone(), t)
        .flex_none()
        .rounded(px(3.))
        .text_size(px(11.5))
        .text_color(t.blue)
        .cursor_pointer()
        .hover(|this| this.underline())
        .child(label)
}
