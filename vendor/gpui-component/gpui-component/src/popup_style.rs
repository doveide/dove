//! dove patch (popup style): the host application's look for drawn popup
//! menus ([`crate::menu::PopupMenu`], which dropdown and context menus are
//! built on) and for tooltips ([`crate::tooltip::Tooltip`]).
//!
//! Without an installed style both keep the stock gpui-component look. An
//! application installs one with [`PopupStyle::install`], again whenever its
//! theme changes; it is read on every render.

use std::{rc::Rc, time::Duration};

use gpui::{
    App, BoxShadow, Div, Global, Hsla, ParentElement as _, Pixels, SharedString, SpringConfig,
    Styled as _, div, px,
};

/// Colours, geometry and motion of popup menus and tooltips.
#[derive(Clone, Debug)]
pub struct PopupStyle {
    // The glass surface shared by menus and tooltips.
    /// Fill, drawn over the backdrop blur.
    pub background: Hsla,
    /// The 1px hairline around the surface.
    pub border: Hsla,
    /// Standard deviation of the blur behind the surface; zero draws none.
    pub backdrop_blur: Pixels,
    /// Drop shadows of the surface.
    pub shadows: Vec<BoxShadow>,
    pub font_family: SharedString,

    // Menus.
    pub menu_radius: Pixels,
    pub menu_padding: Pixels,
    pub menu_min_width: Pixels,
    pub menu_max_width: Pixels,
    pub row_height: Pixels,
    pub row_radius: Pixels,
    pub icon_size: Pixels,
    pub icon_color: Hsla,
    pub text: Hsla,
    pub text_size: Pixels,
    /// Section labels and secondary glyphs (submenu chevrons, link arrows).
    pub muted: Hsla,
    pub label_size: Pixels,
    pub separator: Hsla,
    /// Horizontal inset of separators from the menu's padding box.
    pub separator_inset: Pixels,
    /// Background of the hovered or keyboard-selected row.
    pub highlight: Hsla,
    /// The check mark of checked rows.
    pub check: Hsla,
    /// Opacity of disabled rows.
    pub disabled_opacity: f32,
    /// The spring a menu opens with: it fades in, drops from where it was
    /// opened and widens from its anchored edge.
    pub entrance: SpringConfig,
    /// The spring a row's highlight eases in and out with.
    pub highlight_spring: SpringConfig,
    /// Draw [`crate::native_menu::NativeMenu`]s (input context menus) as
    /// popup menus in the window, in this look, instead of OS menus.
    pub draw_native_menus: bool,

    // Key chips (menu shortcuts and tooltip keys).
    pub key_background: Hsla,
    pub key_border: Hsla,
    pub key_text: Hsla,
    pub key_font_family: SharedString,
    pub key_text_size: Pixels,

    // Tooltips.
    pub tooltip_radius: Pixels,
    pub tooltip_padding_x: Pixels,
    pub tooltip_padding_y: Pixels,
    pub tooltip_text: Hsla,
    pub tooltip_text_size: Pixels,
    pub tooltip_line_height: Pixels,
    /// Gap between a tooltip and what it points at.
    pub tooltip_offset: Pixels,
    /// How long a tooltip takes to fade and rise in.
    pub tooltip_enter: Duration,
    /// How far below its place a tooltip starts rising from.
    pub tooltip_rise: Pixels,
}

struct ActivePopupStyle(Rc<PopupStyle>);

impl Global for ActivePopupStyle {}

impl PopupStyle {
    /// Use `self` for every popup menu and tooltip from now on.
    pub fn install(self, cx: &mut App) {
        cx.set_global(ActivePopupStyle(Rc::new(self)));
    }

    /// The installed style, if any.
    pub fn global(cx: &App) -> Option<Rc<PopupStyle>> {
        cx.try_global::<ActivePopupStyle>()
            .map(|style| style.0.clone())
    }

    /// Whether native menus are drawn in the window instead.
    pub(crate) fn draws_native_menus(cx: &App) -> bool {
        cx.try_global::<ActivePopupStyle>()
            .is_some_and(|style| style.0.draw_native_menus)
    }

    /// A keycap holding `label`.
    pub(crate) fn keycap(&self, label: SharedString) -> Div {
        div()
            .flex_none()
            .h(px(18.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .bg(self.key_background)
            .border_1()
            .border_color(self.key_border)
            .font_family(self.key_font_family.clone())
            .text_size(self.key_text_size)
            .line_height(px(14.))
            .text_color(self.key_text)
            .child(label)
    }

    /// One keycap per part of `keys`, e.g. `Ctrl` `Shift` `P`.
    pub(crate) fn keycaps(&self, keys: &[SharedString]) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(3.))
            .children(keys.iter().map(|key| self.keycap(key.clone())))
    }
}
