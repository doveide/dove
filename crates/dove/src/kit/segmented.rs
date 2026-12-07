//! Segmented controls: the top bar's Code / Agents / Changes / Run (large),
//! and the small ones in headers and the composer (Unified / Split, Ask /
//! Always allow). The selected segment is filled; the others are quiet
//! until hovered.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, tooltip::{ManagedTooltipExt as _, Tooltip}};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::tokens;

type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

struct Segment {
    label: SharedString,
    icon: Option<IconName>,
    trailing: Option<AnyElement>,
    tooltip: Option<SharedString>,
    /// Drawn at this size instead of the control's (the design sizes each
    /// glyph to its look: the top bar's bot is 19px, its file 13px).
    icon_size: Option<f32>,
}

#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    segments: Vec<Segment>,
    selected: Option<usize>,
    large: bool,
    on_select: Option<SelectHandler>,
}

impl Segmented {
    /// A small control (11.5px labels); [`Segmented::large`] for the top bar's.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { id: id.into(), segments: Vec::new(), selected: None, large: false, on_select: None }
    }

    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// A segment with an icon before its label and, after it, `trailing`
    /// (a count or a "2 need you" tag).
    pub fn item_with(
        mut self,
        label: impl Into<SharedString>,
        icon: Option<IconName>,
        trailing: Option<AnyElement>,
        tooltip: Option<SharedString>,
    ) -> Self {
        self.segments.push(Segment { label: label.into(), icon, trailing, tooltip, icon_size: None });
        self
    }

    /// The last segment's icon at `size`.
    pub fn icon_size(mut self, size: f32) -> Self {
        if let Some(segment) = self.segments.last_mut() {
            segment.icon_size = Some(size);
        }
        self
    }

    pub fn selected(mut self, index: Option<usize>) -> Self {
        self.selected = index;
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Segmented {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let large = self.large;
        let hover = t.veil(0x0d);
        let selected_bg = t.veil(0x1a);
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .p(px(if large { 3. } else { 2. }))
            .rounded(px(if large { 9. } else { 7. }))
            .bg(t.veil(0x0a))
            .children(self.segments.into_iter().enumerate().map(|(ix, segment)| {
                let selected = self.selected == Some(ix);
                let on_select = self.on_select.clone();
                let (text, weight) = if selected {
                    (t.text, FontWeight::MEDIUM)
                } else {
                    (t.text_secondary, if large { FontWeight::NORMAL } else { FontWeight::MEDIUM })
                };
                div()
                    .id(ix)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(if large { 7. } else { 5. }))
                    .when(large, |this| this.pt(px(5.)).pb(px(5.)).pl(px(9.)).pr(px(11.)))
                    .when(!large, |this| this.py(px(2.)).px(px(9.)))
                    .rounded(px(if large { 7. } else { 5. }))
                    .text_size(px(if large { 13. } else { 11.5 }))
                    .font_weight(weight)
                    .text_color(text)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(selected, |this| this.bg(selected_bg))
                    .when(!selected, |this| this.hover(move |this| this.bg(hover)))
                    .when_some(on_select, |this, on_select| {
                        this.on_click(move |_, window, cx| on_select(ix, window, cx))
                    })
                    .when_some(segment.tooltip, |this, tooltip| {
                        this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    })
                    .when_some(segment.icon, |this, icon| {
                        this.child(
                            Icon::new(icon)
                                .size(px(segment.icon_size.unwrap_or(if large { 14. } else { 12. })))
                                .text_color(if selected { t.text } else { t.text_secondary }),
                        )
                    })
                    .child(segment.label)
                    .children(segment.trailing)
            }))
    }
}
