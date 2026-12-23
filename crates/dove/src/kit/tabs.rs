//! Tab strip primitive ([`Tabs`]) alongside [`crate::kit::Segmented`].
//!
//! Draws horizontal tabs with an active underline indicator, optional icons,
//! trailing badges/counts, and full `Role::TabList` / `Role::Tab` semantics.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, Control as _, DynamicSpacing, RadiusScale, TextScale},
    theme::tokens,
};

type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

struct TabItem {
    label: SharedString,
    icon: Option<IconName>,
    badge: Option<SharedString>,
}

/// Horizontal tab strip with underline active indicator.
#[derive(IntoElement)]
pub struct Tabs {
    id: ElementId,
    items: Vec<TabItem>,
    selected: usize,
    name: Option<SharedString>,
    on_select: Option<SelectHandler>,
}

impl Tabs {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { id: id.into(), items: Vec::new(), selected: 0, name: None, on_select: None }
    }

    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn tab(mut self, label: impl Into<SharedString>) -> Self {
        self.items.push(TabItem { label: label.into(), icon: None, badge: None });
        self
    }

    pub fn tab_with(mut self, label: impl Into<SharedString>, icon: Option<IconName>, badge: Option<SharedString>) -> Self {
        self.items.push(TabItem { label: label.into(), icon, badge });
        self
    }

    pub fn selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Tabs {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let hover_bg = Color::Hover.resolve(&t);
        let accent = Color::Accent.resolve(&t);
        let selected_text = Color::Default.resolve(&t);
        let idle_text = Color::Secondary.resolve(&t);

        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(DynamicSpacing::Base04.of(&t))
            .border_b_1()
            .border_color(Color::BorderSubtle.resolve(&t))
            .role(accesskit::Role::TabList)
            .when_some(self.name, |this, name| this.aria_label(name))
            .children(self.items.into_iter().enumerate().map(|(ix, item)| {
                let active = ix == self.selected;
                let on_select = self.on_select.clone();
                let color = if active { selected_text } else { idle_text };
                div()
                    .id(ix)
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(DynamicSpacing::Base06.of(&t))
                    .px(DynamicSpacing::Base08.of(&t))
                    .py(DynamicSpacing::Base06.of(&t))
                    .rounded_t(RadiusScale::Sm.of(&t))
                    .cursor_pointer()
                    .control(accesskit::Role::Tab, item.label.clone(), &t)
                    .aria_selected(active)
                    .when(!active, |this| this.hover(move |this| this.bg(hover_bg)))
                    .when_some(on_select, |this, on_select| {
                        this.on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_select(ix, window, cx);
                        })
                    })
                    .when_some(item.icon, |this, icon| this.child(Icon::new(icon).size(px(13.)).text_color(color)))
                    .child(
                        div()
                            .text_size(TextScale::Base.of(&t))
                            .line_height(TextScale::Base.line_height(t.density))
                            .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                            .text_color(color)
                            .whitespace_nowrap()
                            .child(item.label),
                    )
                    .when_some(item.badge, |this, badge| this.child(crate::kit::count(badge, &t)))
                    .when(active, |this| {
                        this.child(div().absolute().left_0().right_0().bottom(px(-1.)).h(px(2.)).rounded_full().bg(accent))
                    })
            }))
    }
}
