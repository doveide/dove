//! Cards, sections, and row layout primitives ([`Card`], [`Section`],
//! [`SettingRow`]) built on [`ElevationIndex`], [`RadiusScale`],
//! [`DynamicSpacing`], [`TextScale`], and [`Color`].

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, DynamicSpacing, ElevationIndex, RadiusScale, TextScale},
    theme::{Tokens, tokens},
};

/// A section's title over its content/card.
#[derive(IntoElement)]
pub struct Section {
    title: SharedString,
    body: AnyElement,
    note: Option<SharedString>,
}

impl Section {
    pub fn new(title: impl Into<SharedString>, body: impl IntoElement) -> Self {
        Self { title: title.into(), body: body.into_any_element(), note: None }
    }

    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }
}

impl RenderOnce for Section {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        section(self.title, self.body, &t).when_some(self.note, |this, text| this.child(note(text, &t)))
    }
}

/// A bordered surface card containing ruled rows or custom children.
#[derive(IntoElement)]
pub struct Card {
    elevation: ElevationIndex,
    rows: Vec<AnyElement>,
}

impl Card {
    pub fn new() -> Self {
        Self { elevation: ElevationIndex::Surface, rows: Vec::new() }
    }

    pub fn elevation(mut self, elevation: ElevationIndex) -> Self {
        self.elevation = elevation;
        self
    }

    pub fn row(mut self, el: impl IntoElement) -> Self {
        self.rows.push(el.into_any_element());
        self
    }

    pub fn rows(mut self, rows: impl IntoIterator<Item = AnyElement>) -> Self {
        self.rows.extend(rows);
        self
    }
}

impl Default for Card {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderOnce for Card {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let last = self.rows.len().saturating_sub(1);
        let divider = Color::BorderSubtle.resolve(&t);
        self.elevation.apply(div().flex().flex_col().w_full().rounded(RadiusScale::Xl.of(&t)), &t).children(
            self.rows
                .into_iter()
                .enumerate()
                .map(move |(ix, row)| div().w_full().when(ix < last, |cell| cell.border_b_1().border_color(divider)).child(row)),
        )
    }
}

/// A standard label + optional description + trailing control row.
#[derive(IntoElement)]
pub struct SettingRow {
    label: SharedString,
    description: Option<SharedString>,
    control: Option<AnyElement>,
}

impl SettingRow {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self { label: label.into(), description: None, control: None }
    }

    pub fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    pub fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }
}

impl RenderOnce for SettingRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        plain_row(self.label, self.description, self.control, &t)
    }
}

/// A group: its title over its card.
pub fn section(title: impl Into<SharedString>, card: impl IntoElement, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base08.of(t))
        .w_full()
        .child(
            div()
                .px(DynamicSpacing::Base04.of(t))
                .text_size(TextScale::Base.of(t))
                .line_height(TextScale::Sm.line_height(t.density))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Color::Secondary.resolve(t))
                .child(title.into()),
        )
        .child(card)
}

/// A card of rows, each but the last ruled off from the next.
pub fn card(rows: Vec<AnyElement>, t: &Tokens) -> Div {
    let last = rows.len().saturating_sub(1);
    let divider = Color::BorderSubtle.resolve(t);
    ElevationIndex::Surface.apply(div().flex().flex_col().w_full().rounded(RadiusScale::Xl.of(t)), t).children(
        rows.into_iter()
            .enumerate()
            .map(move |(ix, row)| div().w_full().when(ix < last, |cell| cell.border_b_1().border_color(divider)).child(row)),
    )
}

/// A row: the text column (label line over its description lines) and the
/// control at the right.
pub fn row(text: impl IntoElement, control: Option<AnyElement>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .w_full()
        .px(px(14.))
        .py(px(11.))
        .child(div().flex_1().min_w_0().flex().flex_col().gap(px(3.)).child(text))
        .children(control)
}

/// A row's primary label.
pub fn label(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .text_size(TextScale::Md.of(t))
        .line_height(TextScale::Md.line_height(t.density))
        .text_color(Color::Default.resolve(t))
        .child(text.into())
}

/// A row's muted description.
pub fn description(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .text_size(TextScale::Base.of(t))
        .line_height(TextScale::Base.line_height(t.density))
        .text_color(Color::Muted.resolve(t))
        .child(text.into())
}

/// A plain row: label, optional description, control.
pub fn plain_row(label_text: impl Into<SharedString>, desc: Option<SharedString>, control: Option<AnyElement>, t: &Tokens) -> Div {
    row(
        div()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base02.of(t))
            .child(label(label_text, t))
            .when_some(desc, |this, desc| this.child(description(desc, t))),
        control,
    )
}

/// A muted footnote under a section's card.
pub fn note(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .px(DynamicSpacing::Base04.of(t))
        .text_size(TextScale::Sm.of(t))
        .line_height(TextScale::Sm.line_height(t.density))
        .text_color(Color::Muted.resolve(t))
        .child(text.into())
}

/// The raised floating card popovers, selects, and confirm dialogs draw in.
pub fn popup_card(t: &Tokens) -> Div {
    ElevationIndex::ElevatedSurface.apply(div().flex().flex_col().rounded(RadiusScale::Xl.of(t)), t)
}
