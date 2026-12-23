//! Modal dialog shell, scrim, and header/body/footer layout helpers.
//!
//! Uses [`ElevationIndex::ModalSurface`], [`Color::Scrim`], [`RadiusScale`],
//! [`DynamicSpacing`], and [`TextScale`].

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, DynamicSpacing, ElevationIndex, RadiusScale, TextScale},
    theme::{Tokens, tokens},
};

/// Full-window translucent backdrop behind a modal [`Dialog`].
pub fn scrim(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    div().id(id).absolute().inset_0().flex().items_center().justify_center().bg(Color::Scrim.resolve(t))
}

/// Dialog header row: title, optional subtitle, and optional trailing control
/// (e.g. a close [`crate::kit::IconBtn`]).
pub fn dialog_header(title: impl Into<SharedString>, subtitle: Option<SharedString>, trailing: Option<AnyElement>, t: &Tokens) -> Div {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(DynamicSpacing::Base12.of(t))
        .w_full()
        .px(DynamicSpacing::Base16.of(t))
        .py(DynamicSpacing::Base12.of(t))
        .border_b_1()
        .border_color(Color::BorderSubtle.resolve(t))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(DynamicSpacing::Base02.of(t))
                .child(
                    div()
                        .text_size(TextScale::Lg.of(t))
                        .line_height(TextScale::Lg.line_height(t.density))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Color::Default.resolve(t))
                        .child(title.into()),
                )
                .when_some(subtitle, |this, subtitle| {
                    this.child(
                        div()
                            .text_size(TextScale::Base.of(t))
                            .line_height(TextScale::Base.line_height(t.density))
                            .text_color(Color::Muted.resolve(t))
                            .child(subtitle),
                    )
                }),
        )
        .children(trailing)
}

/// Dialog content body wrapper with consistent padding and spacing.
pub fn dialog_body(t: &Tokens) -> Div {
    div().flex().flex_col().gap(DynamicSpacing::Base12.of(t)).w_full().p(DynamicSpacing::Base16.of(t))
}

/// Dialog footer bar with right-aligned action buttons and optional leading note.
pub fn dialog_footer(leading: Option<AnyElement>, actions: Vec<AnyElement>, t: &Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.of(t))
        .w_full()
        .px(DynamicSpacing::Base16.of(t))
        .py(DynamicSpacing::Base12.of(t))
        .border_t_1()
        .border_color(Color::BorderSubtle.resolve(t))
        .children(leading)
        .child(div().flex_1())
        .children(actions)
}

/// Composable modal dialog surface using [`ElevationIndex::ModalSurface`].
#[derive(IntoElement)]
pub struct Dialog {
    id: ElementId,
    title: SharedString,
    subtitle: Option<SharedString>,
    width: Pixels,
    header_trailing: Option<AnyElement>,
    body: Vec<AnyElement>,
    footer_leading: Option<AnyElement>,
    footer_actions: Vec<AnyElement>,
}

impl Dialog {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            subtitle: None,
            width: px(460.),
            header_trailing: None,
            body: Vec::new(),
            footer_leading: None,
            footer_actions: Vec::new(),
        }
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn header_trailing(mut self, el: impl IntoElement) -> Self {
        self.header_trailing = Some(el.into_any_element());
        self
    }

    pub fn body(mut self, el: impl IntoElement) -> Self {
        self.body.push(el.into_any_element());
        self
    }

    pub fn footer_leading(mut self, el: impl IntoElement) -> Self {
        self.footer_leading = Some(el.into_any_element());
        self
    }

    pub fn action(mut self, el: impl IntoElement) -> Self {
        self.footer_actions.push(el.into_any_element());
        self
    }
}

impl RenderOnce for Dialog {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let has_footer = self.footer_leading.is_some() || !self.footer_actions.is_empty();
        ElevationIndex::ModalSurface
            .apply(div().id(self.id), &t)
            .flex()
            .flex_col()
            .w(self.width)
            .max_w_full()
            .rounded(RadiusScale::Xl.of(&t))
            .overflow_hidden()
            .role(accesskit::Role::Dialog)
            .aria_label(self.title.clone())
            .child(dialog_header(self.title, self.subtitle, self.header_trailing, &t))
            .when(!self.body.is_empty(), |this| this.child(dialog_body(&t).children(self.body)))
            .when(has_footer, |this| this.child(dialog_footer(self.footer_leading, self.footer_actions, &t)))
    }
}
