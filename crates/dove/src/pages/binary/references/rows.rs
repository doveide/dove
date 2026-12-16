//! The rows the References and Flow panes are built from, with the
//! design's values (frames A3 215502, B1 225468, B3 227865, B5 230609): a
//! section head (`Called by  3`), a site row (the address, the function
//! holding it, the line of C there), and the hint under a list.

use dove_binary::wire::{decompile::TokenKind, excerpt::Excerpt, hex};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::code::ExcerptState;
use crate::theme::{Tokens, with_alpha};

/// A list row's height.
pub(crate) const ROW: f32 = 24.;
/// The address column.
pub(crate) const SITE_W: f32 = 92.;
/// The function column.
pub(crate) const FUNCTION_W: f32 = 136.;
/// The line height of an excerpt.
const CODE_LINE: f32 = 17.;

/// `Called by  3`: a list's title and its count.
pub(crate) fn head(label: impl Into<SharedString>, count: Option<String>, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .w_full()
        .h(px(ROW))
        .gap(px(7.))
        .px(px(8.))
        .items_center()
        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).whitespace_nowrap().child(label.into()))
        .when_some(count, |this, count| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(count)))
}

/// A row: 24 high, the selected one tinted blue.
pub(crate) fn row(id: impl Into<ElementId>, selected: bool, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .w_full()
        .h(px(ROW))
        .px(px(8.))
        .rounded(px(5.))
        .items_center()
        .overflow_hidden()
        .cursor_pointer()
        .when(selected, |this| this.bg(with_alpha(t.link, 0x1a)))
        .when(!selected, |this| this.hover(|style| style.bg(t.veil(0x0a))))
}

/// The address column: `0x140009e6a` in the link colour.
pub(crate) fn site_cell(address: u64, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .w(px(SITE_W))
        .items_center()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .text_color(t.link)
        .whitespace_nowrap()
        .child(hex(address))
}

/// How a function's name is marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pencil {
    None,
    /// You named it (blue).
    Yours,
    /// An agent renamed it and it waits for you (pink).
    Agent,
}

/// The function column: its name (a name the file or the user gave in
/// the text colour, `sub_…` quieter) and the pencil of a renamed one.
pub(crate) fn function_cell(name: SharedString, named: bool, pencil: Pencil, width: f32, t: &Tokens) -> Div {
    let color = match pencil {
        Pencil::None => None,
        Pencil::Yours => Some(t.link),
        Pencil::Agent => Some(t.pink),
    };
    h_flex()
        .flex_none()
        .w(px(width))
        .min_w_0()
        .gap(px(6.))
        .items_center()
        .child(div().min_w_0().truncate().text_size(px(12.)).text_color(if named { t.text } else { t.text_secondary }).child(name))
        .when_some(color, |this, color| this.child(Icon::new(IconName::Pencil).size(px(9.5)).flex_none().text_color(color)))
}

/// A name the engine made up (`sub_140001000`), not the file's or yours.
pub(crate) fn is_generated(name: &str) -> bool {
    name.strip_prefix("sub_").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// A token kind's colour in an excerpt (the design's code colours).
pub(crate) fn kind_color(kind: TokenKind, t: &Tokens) -> Hsla {
    match kind {
        TokenKind::Keyword => t.syntax.keyword,
        TokenKind::Type => t.syntax.type_,
        TokenKind::Function | TokenKind::Import | TokenKind::Intrinsic => t.syntax.function,
        TokenKind::Literal => t.syntax.immediate,
        TokenKind::String => t.syntax.literal,
        TokenKind::Global => t.syntax.constant,
        TokenKind::Field => t.syntax.attribute,
        TokenKind::Label => t.syntax.tag,
        TokenKind::Unknown => t.text_muted,
        TokenKind::Local | TokenKind::Param | TokenKind::Operator | TokenKind::Punct => t.code_text,
    }
}

/// A line of C in the code font with its colours; `marked` pieces (an
/// agent's rename waiting for you) on the pink tint.
pub(crate) fn excerpt_text(excerpt: &Excerpt, marked: impl Fn(Option<u64>, &str) -> bool, t: &Tokens) -> StyledText {
    let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = excerpt
        .pieces
        .iter()
        .map(|piece| {
            let background = marked(piece.address, &excerpt.text[piece.range.clone()]).then(|| with_alpha(t.pink, 0x33));
            (
                piece.range.clone(),
                HighlightStyle { color: Some(kind_color(piece.kind, t)), background_color: background, ..HighlightStyle::default() },
            )
        })
        .collect();
    StyledText::new(excerpt.text.clone()).with_highlights(highlights)
}

/// The excerpt cell: the line, a quiet dot while it is read, nothing when
/// no line holds the site.
pub(crate) fn excerpt_cell(state: &ExcerptState, marked: impl Fn(Option<u64>, &str) -> bool, t: &Tokens) -> Div {
    let cell = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .line_height(px(CODE_LINE))
        .text_color(t.code_text);
    match state {
        ExcerptState::Ready(excerpt) => cell.child(excerpt_text(excerpt, marked, t)),
        ExcerptState::Reading => cell.text_color(t.text_faint).child("…"),
        ExcerptState::None => cell,
    }
}

/// The line under a list: what is read and what is inferred.
pub(crate) fn hint(id: impl Into<ElementId>, text: impl Into<SharedString>, detail: Option<SharedString>, t: &Tokens) -> Stateful<Div> {
    use gpui_kit::component::tooltip::{ManagedTooltipExt as _, Tooltip};
    h_flex()
        .id(id)
        .flex_none()
        .w_full()
        .gap(px(6.))
        .px(px(8.))
        .items_center()
        .child(Icon::new(IconName::Info).size(px(12.)).flex_none().text_color(t.text_faint))
        .child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_faint).child(text.into()))
        .when_some(detail, |this, detail| this.managed_tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx)))
}

/// The design's small grey tag (`import`, `in this function`).
pub(crate) fn tag(label: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(px(5.))
        .rounded(px(4.))
        .bg(t.veil(0x12))
        .text_size(px(10.5))
        .text_color(t.text_muted)
        .whitespace_nowrap()
        .child(label.into())
}

/// A quiet line in a list: waiting, empty, or the engine's message.
pub(crate) fn quiet(text: impl Into<SharedString>, t: &Tokens) -> Div {
    h_flex().flex_none().w_full().h(px(ROW)).px(px(8.)).items_center().text_size(px(12.)).text_color(t.text_muted).child(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn only_engine_made_names_are_generated() {
        assert!(is_generated("sub_14000d2c0"));
        assert!(!is_generated("ShowOpenDialog"));
        assert!(!is_generated("sub_main"));
        assert!(!is_generated("sub_"));
    }
}
