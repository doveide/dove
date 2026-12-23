//! Inline text action link ([`Link`] and [`link`]).

use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, Control as _, TextScale},
    theme::{Tokens, tokens},
};

type LinkHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Inline semantic link styled with [`Color::Info`].
#[derive(IntoElement)]
pub struct Link {
    id: ElementId,
    label: SharedString,
    size: Option<Pixels>,
    disabled: bool,
    on_click: Option<LinkHandler>,
}

impl Link {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self { id: id.into(), label: label.into(), size: None, disabled: false, on_click: None }
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.size = Some(size);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Link {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let size = self.size.unwrap_or_else(|| TextScale::Base.of(&t));
        let disabled = self.disabled;
        let on_click = self.on_click;
        div()
            .id(self.id)
            .flex_none()
            .text_size(size)
            .line_height(px(15.))
            .text_color(Color::Info.resolve(&t))
            .when(disabled, |this| this.opacity(0.45).role(accesskit::Role::Link).aria_label(self.label.clone()).aria_disabled(true))
            .when(!disabled, |this| {
                this.control(accesskit::Role::Link, self.label.clone(), &t).cursor_pointer().hover(|this| this.underline()).when_some(
                    on_click,
                    |this, on_click| {
                        this.on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_click(window, cx);
                        })
                    },
                )
            })
            .child(self.label)
    }
}

/// Functional shorthand returning a [`Stateful<Div>`] so callers can add
/// `.invisible().group_hover(...)` or tooltips.
pub fn link(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    size: f32,
    t: &Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id(id)
        .control(accesskit::Role::Link, text.clone(), t)
        .flex_none()
        .text_size(px(size))
        .line_height(px(15.))
        .text_color(Color::Info.resolve(t))
        .cursor_pointer()
        .hover(|this| this.underline())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx)
        })
        .child(text)
}
