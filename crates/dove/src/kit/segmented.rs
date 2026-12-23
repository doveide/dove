//! Segmented controls: the top bar's Code / Agents / Changes / Run (large),
//! and the small ones in headers and the composer (Unified / Split, Ask /
//! Always allow). The selected segment is filled; the others are quiet
//! until hovered.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::kit::Control as _;
use crate::motion;
use crate::theme::tokens;

/// Measured positions of a [`Segmented`] control's container and each tab,
/// so the active pill glides smoothly between tabs with a spring.
#[derive(Default)]
struct BoundsState {
    row: Rc<Cell<Option<Bounds<Pixels>>>>,
    items: Rc<RefCell<Vec<Option<Bounds<Pixels>>>>>,
}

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
    /// What a screen reader calls the whole control ("Views").
    name: Option<SharedString>,
}

impl Segmented {
    /// A small control (11.5px labels); [`Segmented::large`] for the top bar's.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { id: id.into(), segments: Vec::new(), selected: None, large: false, on_select: None, name: None }
    }

    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// Names the control for screen readers.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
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
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let large = self.large;
        let hover = t.surface_hover;
        let selected_bg = t.border_default;
        let count = self.segments.len();
        let key_tag = format!("{:?}", self.id);
        let state = window.use_keyed_state(SharedString::from(format!("segmented-bounds-{key_tag}")), cx, |_, _| BoundsState::default());
        let (row_slot, items_slot, slider_target) = {
            let state = state.read(cx);
            {
                let mut items = state.items.borrow_mut();
                if items.len() != count {
                    items.resize(count, None);
                }
            }
            let target = (!cx.reduce_motion())
                .then(|| {
                    let sel = self.selected?;
                    let row = state.row.get()?;
                    let tab = state.items.borrow().get(sel).copied().flatten()?;
                    Some((tab.origin.x - row.origin.x, tab.origin.y - row.origin.y, tab.size.width, tab.size.height))
                })
                .flatten();
            (state.row.clone(), state.items.clone(), target)
        };
        let has_slider = slider_target.is_some();
        let pill_radius = if large { 7. } else { 5. };
        let slider = slider_target.map(|(x, y, width, height)| {
            div()
                .absolute()
                .top(y)
                .h(height)
                .rounded(px(pill_radius))
                .bg(selected_bg)
                .with_spring(
                    SharedString::from(format!("segmented-pill-x-{key_tag}")),
                    SpringAnimation::new(motion::spring_snappy()).to(x),
                    |el, x| el.left(x),
                )
                .with_spring(
                    SharedString::from(format!("segmented-pill-w-{key_tag}")),
                    SpringAnimation::new(motion::spring_snappy()).to(width),
                    |el, w| el.map_element(|el| el.w(w)),
                )
        });
        let row_probe = canvas(
            move |bounds, window, _| {
                if row_slot.replace(Some(bounds)).is_none() {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        div()
            .id(self.id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .p(px(if large { 3. } else { 2. }))
            .rounded(px(if large { 9. } else { 7. }))
            .bg(t.surface_subtle)
            .role(accesskit::Role::TabList)
            .when_some(self.name, |this, name| this.aria_label(name))
            .child(row_probe)
            .children(slider)
            .children(self.segments.into_iter().enumerate().map(|(ix, segment)| {
                let selected = self.selected == Some(ix);
                let on_select = self.on_select.clone();
                let items_slot = items_slot.clone();
                let tab_probe = canvas(
                    move |bounds, _, _| {
                        let mut items = items_slot.borrow_mut();
                        if let Some(slot) = items.get_mut(ix) {
                            *slot = Some(bounds);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0();
                let (text, weight) = if selected {
                    (t.text, FontWeight::MEDIUM)
                } else {
                    (t.text_secondary, if large { FontWeight::NORMAL } else { FontWeight::MEDIUM })
                };
                div()
                    .id(ix)
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(if large { 7. } else { 5. }))
                    .when(large, |this| this.pt(px(5.)).pb(px(5.)).pl(px(9.)).pr(px(11.)))
                    .when(!large, |this| this.py(px(2.)).px(px(9.)))
                    .rounded(px(pill_radius))
                    .text_size(px(if large { 13. } else { 11.5 }))
                    .font_weight(weight)
                    .text_color(text)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    // An icon alone is named by its tooltip.
                    .control(
                        accesskit::Role::Tab,
                        if segment.label.is_empty() { segment.tooltip.clone().unwrap_or_default() } else { segment.label.clone() },
                        &t,
                    )
                    .aria_selected(selected)
                    .when(selected && !has_slider, |this| this.bg(selected_bg))
                    .when(!selected, |this| this.hover(move |this| this.bg(hover)))
                    .when_some(on_select, |this, on_select| this.on_click(move |_, window, cx| on_select(ix, window, cx)))
                    .when_some(segment.tooltip, |this, tooltip| {
                        this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    })
                    .child(tab_probe)
                    .when_some(segment.icon, |this, icon| {
                        this.child(
                            Icon::new(icon).size(px(segment.icon_size.unwrap_or(if large { 14. } else { 12. }))).text_color(if selected {
                                t.text
                            } else {
                                t.text_secondary
                            }),
                        )
                    })
                    .when(!segment.label.is_empty(), |this| this.child(segment.label))
                    .children(segment.trailing)
            }))
    }
}
