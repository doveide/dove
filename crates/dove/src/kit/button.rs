//! Buttons. Every button in the design is one of three kinds in one of
//! three sizes:
//!
//! - **primary**: light fill, dark semibold text (Keep, Allow, Commit);
//! - **outline**: a hairline stroke (Deny, Undo, Review, Take over);
//! - **soft**: a faint fill, medium weight (New task).
//!
//! Small is the 20px button of a hunk bar or a terminal strip, medium the
//! 23px one of cards and headers, large the 25px one that ends a flow
//! ("Keep all 9 files"). [`IconBtn`] is the square, icon-only button.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, tooltip::{ManagedTooltipExt as _, Tooltip}};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::kit::Control as _;
use crate::theme::tokens;

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kind {
    Primary,
    #[default]
    Outline,
    Soft,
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

/// A labelled button; outline and medium unless told otherwise.
#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    label: SharedString,
    icon: Option<IconName>,
    kbd: Option<SharedString>,
    kind: Kind,
    size: Size,
    disabled: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl Btn {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            kbd: None,
            kind: Kind::default(),
            size: Size::default(),
            disabled: false,
            tooltip: None,
            on_click: None,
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

    pub fn small(mut self) -> Self {
        self.size = Size::Small;
        self
    }

    pub fn large(mut self) -> Self {
        self.size = Size::Large;
        self
    }

    /// The design's request buttons: 12px text on a 15px line with 4px
    /// padding, so an outline one is 25px tall and a primary one 23px
    /// (Deny / Allow / Review in the agents panel, 5001 and 4315).
    pub fn tall(mut self) -> Self {
        self.size = Size::Tall;
        self
    }

    /// The task list's request buttons: 11.5px text on a 14px line with
    /// 2px / 8px padding, so an outline one is 20px tall and a primary one
    /// 18px (Deny / Allow / See files in 6110).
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

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Btn {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        // Padding (y, x), radius, text and icon size: the design's buttons.
        let (pad_y, pad_x, radius, text_size, icon_size) = match (self.kind, self.size) {
            (_, Size::Small) => (2., 9., 5., 11.5, 13.),
            // The soft "New task" button: a rounder 23px pill.
            (Kind::Soft, Size::Medium) => (4., 9., 7., 12., 15.),
            (Kind::Primary, Size::Medium) => (4., 10., 6., 12., 14.),
            (_, Size::Medium) => (3., 10., 6., 12., 14.),
            (_, Size::Large) => (5., 12., 6., 12.5, 15.),
            (_, Size::Tall) => (4., 10., 6., 12., 14.),
            (_, Size::Compact) => (2., 8., 6., 11.5, 13.),
        };
        let (bg, hover_bg, text, weight) = match self.kind {
            Kind::Primary => (t.primary, t.primary.opacity(0.88), t.on_primary, FontWeight::SEMIBOLD),
            Kind::Outline => (t.veil(0x00), t.veil(0x0d), t.text, FontWeight::NORMAL),
            Kind::Soft => (t.veil(0x12), t.veil(0x1a), t.text, FontWeight::MEDIUM),
        };
        // A small outline button reads secondary ("Undo" beside "Keep").
        let text = if self.kind == Kind::Outline && self.size == Size::Small && self.kbd.is_none() {
            t.text_secondary
        } else {
            text
        };
        let stroke = match (self.kind, self.size) {
            (Kind::Outline, Size::Small) => Some(t.veil(0x1f)),
            (Kind::Outline, _) => Some(t.veil(0x24)),
            _ => None,
        };
        let kbd_color = if self.kind == Kind::Primary { t.text_faint } else { t.text_muted };
        let icon_color = if self.kind == Kind::Primary { t.on_primary } else { text };
        let disabled = self.disabled;
        let on_click = self.on_click;
        let tooltip = self.tooltip;
        // What a screen reader names it: its label, else (an icon alone) its
        // tooltip.
        let name: SharedString = if self.label.is_empty() { tooltip.clone().unwrap_or_default() } else { self.label.clone() };
        let keys = self.kbd.clone();
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(if self.size == Size::Small { 6. } else { 5. }))
            .py(px(pad_y))
            .px(px(pad_x))
            .when(self.kind == Kind::Soft && self.size == Size::Medium && self.icon.is_some(), |this| this.pl(px(7.)))
            .rounded(px(radius))
            .bg(bg)
            .when_some(stroke, |this, stroke| this.border_1().border_color(stroke))
            .text_size(px(text_size))
            .when(self.size == Size::Tall, |this| this.line_height(px(15.)))
            .when(self.size == Size::Compact, |this| this.line_height(px(14.)))
            .font_weight(weight)
            .text_color(text)
            .whitespace_nowrap()
            .when(disabled, |this| this.opacity(0.4).role(accesskit::Role::Button).aria_label(name.clone()).aria_disabled(true))
            .when(!disabled, |this| this.control(accesskit::Role::Button, name, &t))
            .when_some(keys, |this, keys| this.aria_keyshortcuts(keys))
            .when(!disabled, |this| {
                this.cursor_pointer()
                    .hover(move |this| this.bg(hover_bg))
                    .when_some(on_click, |this, on_click| {
                        this.on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            on_click(event, window, cx)
                        })
                    })
            })
            .when_some(tooltip, |this, tooltip| {
                this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            })
            .when_some(self.icon, |this, icon| {
                this.child(Icon::new(icon).size(px(icon_size)).text_color(icon_color))
            })
            .child(self.label)
            .when_some(self.kbd, |this, kbd| {
                this.child(
                    div()
                        .font_family(t.mono_font.clone())
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(10.))
                        .text_color(kbd_color)
                        .child(kbd),
                )
            })
    }
}

/// A square button with only an icon: the gear, Split's ⋯, a panel's +.
#[derive(IntoElement)]
pub struct IconBtn {
    id: ElementId,
    icon: IconName,
    size: Pixels,
    icon_size: Pixels,
    radius: Pixels,
    color: Option<Hsla>,
    tooltip: Option<SharedString>,
    /// What a screen reader calls it when there is no tooltip to say it.
    name: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl IconBtn {
    /// A 26px button with a 15px icon; [`IconBtn::size`] changes both.
    pub fn new(id: impl Into<ElementId>, icon: IconName) -> Self {
        Self {
            id: id.into(),
            icon,
            size: px(26.),
            icon_size: px(15.),
            radius: px(6.),
            color: None,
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
        self.radius = px(radius);
        self
    }

    /// The icon's colour, instead of the secondary ink.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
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

impl RenderOnce for IconBtn {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let hover = t.veil(0x0d);
        let color = self.color.unwrap_or(t.text_secondary);
        let on_click = self.on_click;
        let name: SharedString = self.name.or_else(|| self.tooltip.clone()).unwrap_or_else(|| format!("{:?}", self.icon).into());
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(self.size)
            .rounded(self.radius)
            .cursor_pointer()
            .control(accesskit::Role::Button, name, &t)
            .hover(move |this| this.bg(hover))
            .when_some(on_click, |this, on_click| {
                this.on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    on_click(event, window, cx)
                })
            })
            .when_some(self.tooltip, |this, tooltip| {
                this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            })
            .child(Icon::new(self.icon).size(self.icon_size).text_color(color))
    }
}
