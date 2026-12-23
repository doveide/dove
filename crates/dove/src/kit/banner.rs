//! Inline status and notice banner ([`Banner`]) with semantic tones.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, DynamicSpacing, RadiusScale, TextScale},
    theme::{Tokens, tokens, with_alpha},
};

/// Semantic tone of a [`Banner`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BannerTone {
    #[default]
    Info,
    Warning,
    Danger,
    Success,
}

impl BannerTone {
    pub fn color(self, t: &Tokens) -> Hsla {
        match self {
            BannerTone::Info => Color::Info.resolve(t),
            BannerTone::Warning => Color::Warning.resolve(t),
            BannerTone::Danger => Color::Danger.resolve(t),
            BannerTone::Success => Color::Success.resolve(t),
        }
    }

    pub fn default_icon(self) -> IconName {
        match self {
            BannerTone::Info => IconName::Info,
            BannerTone::Warning => IconName::TriangleAlert,
            BannerTone::Danger => IconName::CircleAlert,
            BannerTone::Success => IconName::CircleCheck,
        }
    }
}

/// Inline status banner with tone-tinted background, hairline border, icon,
/// title, optional body, and trailing actions.
#[derive(IntoElement)]
pub struct Banner {
    tone: BannerTone,
    icon: Option<IconName>,
    title: SharedString,
    body: Option<SharedString>,
    trailing: Vec<AnyElement>,
}

impl Banner {
    pub fn new(tone: BannerTone, title: impl Into<SharedString>) -> Self {
        Self { tone, icon: None, title: title.into(), body: None, trailing: Vec::new() }
    }

    pub fn info(title: impl Into<SharedString>) -> Self {
        Self::new(BannerTone::Info, title)
    }

    pub fn warning(title: impl Into<SharedString>) -> Self {
        Self::new(BannerTone::Warning, title)
    }

    pub fn danger(title: impl Into<SharedString>) -> Self {
        Self::new(BannerTone::Danger, title)
    }

    pub fn success(title: impl Into<SharedString>) -> Self {
        Self::new(BannerTone::Success, title)
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn body(mut self, body: impl Into<SharedString>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn trailing(mut self, el: impl IntoElement) -> Self {
        self.trailing.push(el.into_any_element());
        self
    }
}

impl RenderOnce for Banner {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let accent = self.tone.color(&t);
        let bg = with_alpha(accent, if t.dark { 0x1c } else { 0x16 });
        let border = with_alpha(accent, if t.dark { 0x48 } else { 0x40 });
        let icon = self.icon.unwrap_or_else(|| self.tone.default_icon());
        let has_body = self.body.is_some();

        div()
            .flex()
            .w_full()
            .when(has_body, |this| this.items_start())
            .when(!has_body, |this| this.items_center())
            .gap(DynamicSpacing::Base08.of(&t))
            .px(DynamicSpacing::Base12.of(&t))
            .py(DynamicSpacing::Base08.of(&t))
            .rounded(RadiusScale::Lg.of(&t))
            .bg(bg)
            .border_1()
            .border_color(border)
            .child(div().flex_none().when(has_body, |this| this.pt(px(2.))).child(Icon::new(icon).size(px(15.)).text_color(accent)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(DynamicSpacing::Base02.of(&t))
                    .child(
                        div()
                            .text_size(TextScale::Base.of(&t))
                            .line_height(TextScale::Base.line_height(t.density))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Color::Default.resolve(&t))
                            .child(self.title),
                    )
                    .when_some(self.body, |this, body| {
                        this.child(
                            div()
                                .text_size(TextScale::Sm.of(&t))
                                .line_height(TextScale::Sm.line_height(t.density))
                                .text_color(Color::Secondary.resolve(&t))
                                .child(body),
                        )
                    }),
            )
            .when(!self.trailing.is_empty(), |this| {
                this.child(div().flex().flex_none().items_center().gap(DynamicSpacing::Base06.of(&t)).children(self.trailing))
            })
    }
}
