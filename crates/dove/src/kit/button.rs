//! Canonical buttons: [`Btn`], [`IconBtn`], and the [`Stateful<Div>`] button
//! helpers [`primary_button`] / [`outline_button`].
//!
//! Every button resolves colours through [`Color`] and scales radii/typography
//! through [`RadiusScale`], [`DynamicSpacing`], and [`TextScale`]. Both [`Btn`]
//! and [`IconBtn`] implement [`Styled`], [`InteractiveElement`], [`Selectable`],
//! and [`DropdownMenu`] so they drop in cleanly as toolbar buttons, form
//! actions, and dropdown menu triggers.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Selectable,
    menu::DropdownMenu,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, Control as _, DynamicSpacing, RadiusScale, TextScale},
    theme::{Tokens, tokens},
};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kind {
    Primary,
    #[default]
    Outline,
    Soft,
    Ghost,
    Danger,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Size {
    Small,
    #[default]
    Medium,
    Large,
    /// Medium's look on the design's 15px line: [`Btn::tall`].
    Tall,
    /// The task list's request buttons: [`Btn::compact`].
    Compact,
}

/// A labelled or custom-content button; outline and medium unless told
/// otherwise.
#[derive(IntoElement)]
pub struct Btn {
    base: Stateful<Div>,
    label: SharedString,
    icon: Option<IconName>,
    kbd: Option<SharedString>,
    kind: Kind,
    size: Size,
    disabled: bool,
    selected: bool,
    tab_stop: bool,
    tooltip: Option<SharedString>,
    name: Option<SharedString>,
    on_click: Option<ClickHandler>,
    children: Vec<AnyElement>,
}

impl Btn {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            base: div().id(id.into()),
            label: label.into(),
            icon: None,
            kbd: None,
            kind: Kind::default(),
            size: Size::default(),
            disabled: false,
            selected: false,
            tab_stop: true,
            tooltip: None,
            name: None,
            on_click: None,
            children: Vec::new(),
        }
    }

    pub fn primary(mut self) -> Self {
        self.kind = Kind::Primary;
        self
    }

    pub fn outline(mut self) -> Self {
        self.kind = Kind::Outline;
        self
    }

    pub fn soft(mut self) -> Self {
        self.kind = Kind::Soft;
        self
    }

    /// Transparent at rest with a subtle hover fill (for toolbar and inline
    /// actions).
    pub fn ghost(mut self) -> Self {
        self.kind = Kind::Ghost;
        self
    }

    /// Destructive action button using [`Color::Danger`] and [`Color::OnDanger`].
    pub fn danger(mut self) -> Self {
        self.kind = Kind::Danger;
        self
    }

    pub fn small(mut self) -> Self {
        self.size = Size::Small;
        self
    }

    pub fn large(mut self) -> Self {
        self.size = Size::Large;
        self
    }

    /// The design's request buttons: 12px text on a 15px line with 4px
    /// padding.
    pub fn tall(mut self) -> Self {
        self.size = Size::Tall;
        self
    }

    /// The task list's request buttons: 11.5px text on a 14px line with
    /// 2px / 8px padding.
    pub fn compact(mut self) -> Self {
        self.size = Size::Compact;
        self
    }

    /// An icon before the label.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A shortcut after the label, in faint mono ("Keep  Ctrl Y").
    pub fn kbd(mut self, keys: impl Into<SharedString>) -> Self {
        self.kbd = Some(keys.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Accessible name override when label/tooltip are absent or icon-only.
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Styled for Btn {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for Btn {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl ParentElement for Btn {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Selectable for Btn {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl DropdownMenu for Btn {}

impl RenderOnce for Btn {
    fn render(mut self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let caller_style = std::mem::take(self.base.style());
        let (pad_y, pad_x, radius, text_size, icon_size) = match (self.kind, self.size) {
            (_, Size::Small) => (2., 9., RadiusScale::Sm.of(&t), TextScale::Sm.of(&t), 13.),
            (Kind::Soft, Size::Medium) => (4., 9., RadiusScale::Lg.of(&t), TextScale::Base.of(&t), 15.),
            (Kind::Primary | Kind::Danger, Size::Medium) => (4., 10., RadiusScale::Md.of(&t), TextScale::Base.of(&t), 14.),
            (_, Size::Medium) => (3., 10., RadiusScale::Md.of(&t), TextScale::Base.of(&t), 14.),
            (_, Size::Large) => (5., 12., RadiusScale::Md.of(&t), TextScale::Base.of(&t), 15.),
            (_, Size::Tall) => (4., 10., RadiusScale::Md.of(&t), TextScale::Base.of(&t), 14.),
            (_, Size::Compact) => (2., 8., RadiusScale::Md.of(&t), TextScale::Sm.of(&t), 13.),
        };
        let (bg, hover_bg, text, weight) = match self.kind {
            Kind::Primary => (t.primary, t.primary.opacity(0.88), t.on_primary, FontWeight::SEMIBOLD),
            Kind::Danger => {
                (Color::Danger.resolve(&t), Color::Danger.resolve(&t).opacity(0.88), Color::OnDanger.resolve(&t), FontWeight::SEMIBOLD)
            }
            Kind::Outline => (t.surface_step(0.0), Color::Subtle.resolve(&t), Color::Default.resolve(&t), FontWeight::NORMAL),
            Kind::Soft => {
                (Color::BorderSubtle.resolve(&t), Color::BorderDefault.resolve(&t), Color::Default.resolve(&t), FontWeight::MEDIUM)
            }
            Kind::Ghost => (
                if self.selected { Color::Active.resolve(&t) } else { t.surface_step(0.0) },
                Color::Hover.resolve(&t),
                Color::Default.resolve(&t),
                FontWeight::NORMAL,
            ),
        };
        let text =
            if self.kind == Kind::Outline && self.size == Size::Small && self.kbd.is_none() { Color::Secondary.resolve(&t) } else { text };
        let stroke = match (self.kind, self.size) {
            (Kind::Outline, Size::Small) => Some(Color::BorderDefault.resolve(&t)),
            (Kind::Outline, _) => Some(Color::BorderStrong.resolve(&t)),
            _ => None,
        };
        let kbd_color = match self.kind {
            Kind::Primary | Kind::Danger => Color::Faint.resolve(&t),
            _ => Color::Muted.resolve(&t),
        };
        let icon_color = match self.kind {
            Kind::Primary => t.on_primary,
            Kind::Danger => Color::OnDanger.resolve(&t),
            _ => text,
        };
        let disabled = self.disabled;
        let on_click = self.on_click;
        let tooltip = self.tooltip;
        let name: SharedString =
            self.name.or_else(|| (!self.label.is_empty()).then(|| self.label.clone())).or_else(|| tooltip.clone()).unwrap_or_default();
        let keys = self.kbd.clone();
        let tab_stop = self.tab_stop;

        let mut el = self
            .base
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(if self.size == Size::Small { DynamicSpacing::Base06.of(&t) } else { px(5.) })
            .py(px(pad_y))
            .px(px(pad_x))
            .when(self.kind == Kind::Soft && self.size == Size::Medium && self.icon.is_some(), |this| this.pl(px(7.)))
            .rounded(radius)
            .bg(bg)
            .when_some(stroke, |this, stroke| this.border_1().border_color(stroke))
            .text_size(text_size)
            .when(self.size == Size::Tall, |this| this.line_height(px(15.)))
            .when(self.size == Size::Compact, |this| this.line_height(px(14.)))
            .font_weight(weight)
            .text_color(text)
            .whitespace_nowrap()
            .when(disabled, |this| this.opacity(0.4).role(accesskit::Role::Button).aria_label(name.clone()).aria_disabled(true))
            .when(!disabled && tab_stop, |this| this.control(accesskit::Role::Button, name.clone(), &t))
            .when(!disabled && !tab_stop, |this| this.role(accesskit::Role::Button).aria_label(name))
            .when_some(keys, |this, keys| this.aria_keyshortcuts(keys))
            .when(!disabled, |this| {
                this.cursor_pointer().hover(move |this| this.bg(hover_bg)).when_some(on_click, |this, on_click| {
                    this.on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        on_click(event, window, cx)
                    })
                })
            })
            .when_some(tooltip, |this, tooltip| this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)))
            .when_some(self.icon, |this, icon| this.child(Icon::new(icon).size(px(icon_size)).text_color(icon_color)))
            .when(!self.label.is_empty(), |this| this.child(self.label))
            .children(self.children)
            .when_some(self.kbd, |this, kbd| {
                this.child(
                    div()
                        .font_family(t.mono_font.clone())
                        .font_weight(FontWeight::NORMAL)
                        .text_size(TextScale::Xs.of(&t))
                        .text_color(kbd_color)
                        .child(kbd),
                )
            });

        el.style().refine(&caller_style);
        el
    }
}

/// A square button with only an icon: the gear, Split's `⋯`, a panel's `+`.
#[derive(IntoElement)]
pub struct IconBtn {
    base: Stateful<Div>,
    icon: IconName,
    size: Pixels,
    icon_size: Pixels,
    radius: Option<Pixels>,
    color: Option<Hsla>,
    disabled: bool,
    selected: bool,
    tab_stop: bool,
    tooltip: Option<SharedString>,
    /// What a screen reader calls it when there is no tooltip to say it.
    name: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl IconBtn {
    /// A 26px button with a 15px icon; [`IconBtn::size`] changes both.
    pub fn new(id: impl Into<ElementId>, icon: IconName) -> Self {
        Self {
            base: div().id(id.into()),
            icon,
            size: px(26.),
            icon_size: px(15.),
            radius: None,
            color: None,
            disabled: false,
            selected: false,
            tab_stop: true,
            tooltip: None,
            name: None,
            on_click: None,
        }
    }

    /// The button's side and its icon's.
    pub fn size(mut self, size: f32, icon: f32) -> Self {
        self.size = px(size);
        self.icon_size = px(icon);
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = Some(px(radius));
        self
    }

    /// The icon's colour, instead of the secondary ink.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Names the button for screen readers without a tooltip ("Clear search").
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Styled for IconBtn {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for IconBtn {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl Selectable for IconBtn {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl DropdownMenu for IconBtn {}

impl RenderOnce for IconBtn {
    fn render(mut self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let caller_style = std::mem::take(self.base.style());
        let hover = Color::Hover.resolve(&t);
        let active_bg = Color::Active.resolve(&t);
        let color = self.color.unwrap_or_else(|| Color::Secondary.resolve(&t));
        let radius = self.radius.unwrap_or_else(|| RadiusScale::Md.of(&t));
        let on_click = self.on_click;
        let disabled = self.disabled;
        let tab_stop = self.tab_stop;
        let name: SharedString = self.name.or_else(|| self.tooltip.clone()).unwrap_or_else(|| format!("{:?}", self.icon).into());

        let mut el = self
            .base
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(self.size)
            .rounded(radius)
            .when(self.selected, |this| this.bg(active_bg))
            .when(disabled, |this| this.opacity(0.4).role(accesskit::Role::Button).aria_label(name.clone()).aria_disabled(true))
            .when(!disabled && tab_stop, |this| this.control(accesskit::Role::Button, name.clone(), &t))
            .when(!disabled && !tab_stop, |this| this.role(accesskit::Role::Button).aria_label(name))
            .when(!disabled, |this| {
                this.cursor_pointer().hover(move |this| this.bg(hover)).when_some(on_click, |this, on_click| {
                    this.on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        on_click(event, window, cx)
                    })
                })
            })
            .when_some(self.tooltip, |this, tooltip| {
                this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            })
            .child(Icon::new(self.icon).size(self.icon_size).text_color(color));

        el.style().refine(&caller_style);
        el
    }
}

/// Functional outline button returning a [`Stateful<Div>`] for settings rows
/// and dialogs that chain additional handlers or tooltips.
pub fn outline_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    t: &Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(9.))
        .py(px(3.))
        .rounded(RadiusScale::Md.of(t))
        .border_1()
        .border_color(Color::BorderStrong.resolve(t))
        .cursor_pointer()
        .hover(|this| this.bg(Color::Hover.resolve(t)))
        .text_size(TextScale::Base.of(t))
        .line_height(px(15.))
        .text_color(Color::Default.resolve(t))
        .control(accesskit::Role::Button, text.clone(), t)
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(text)
}

/// Functional primary button returning a [`Stateful<Div>`] for settings rows
/// and dialogs that chain additional handlers or tooltips.
pub fn primary_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    t: &Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .px(px(10.))
        .py(px(3.))
        .rounded(RadiusScale::Md.of(t))
        .bg(t.primary)
        .cursor_pointer()
        .hover(|this| this.opacity(0.9))
        .text_size(TextScale::Base.of(t))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
        .control(accesskit::Role::Button, text.clone(), t)
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(text)
}
