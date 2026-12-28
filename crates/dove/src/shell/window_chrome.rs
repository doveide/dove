//! Native window controls shared by Dove title bars.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, InteractiveElementExt as _, h_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{actions::CloseWindow, theme::Tokens};

const HEIGHT_POINTS: f32 = 44.;
pub(crate) const HEIGHT: Pixels = px(HEIGHT_POINTS);
pub(crate) const LEFT_PAD: Pixels = px(16.);
const GAP: Pixels = px(8.);
const CAPTION_WIDTH: Pixels = px(46.);
const TRAFFIC_LIGHT_HEIGHT: f32 = 14.;

/// macOS close button position at unzoomed title bar height.
pub(crate) const TRAFFIC_LIGHTS: Point<Pixels> = point(LEFT_PAD, px((HEIGHT_POINTS - TRAFFIC_LIGHT_HEIGHT) / 2.));
/// Space past three 14pt buttons, two 9pt gaps, and a final 14pt gap.
const TRAFFIC_LIGHTS_PAD: Pixels = px(16. + 3. * 14. + 2. * 9. + 14.);

/// A window caption button.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Caption {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Caption {
    fn id(self) -> &'static str {
        match self {
            Caption::Minimize => "minimize",
            Caption::Maximize => "maximize",
            Caption::Restore => "restore",
            Caption::Close => "close",
        }
    }

    /// The glyph and its box: the square is drawn smaller so its outline
    /// matches the dash and the cross.
    fn icon(self) -> (IconName, Pixels) {
        match self {
            Caption::Minimize => (IconName::Minus, px(16.)),
            Caption::Maximize => (IconName::Square, px(13.)),
            Caption::Restore => (IconName::Copy, px(13.)),
            Caption::Close => (IconName::X, px(16.)),
        }
    }

    fn area(self) -> WindowControlArea {
        match self {
            Caption::Minimize => WindowControlArea::Min,
            Caption::Maximize | Caption::Restore => WindowControlArea::Max,
            Caption::Close => WindowControlArea::Close,
        }
    }

    fn render(self, corner: Pixels, t: &Tokens) -> Stateful<Div> {
        let close = self == Caption::Close;
        let (hover_bg, hover_fg) = if close { (t.danger, t.on_primary) } else { (t.hover_bg, t.text) };
        let (icon, size) = self.icon();
        let name = match self {
            Caption::Minimize => "Minimize",
            Caption::Maximize => "Maximize",
            Caption::Restore => "Restore",
            Caption::Close => "Close",
        };
        div()
            .id(self.id())
            .role(accesskit::Role::Button)
            .aria_label(name)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(CAPTION_WIDTH)
            .h_full()
            .text_color(t.text_secondary)
            // The close button sits in the window's top-right corner.
            .when(close, |this| this.rounded_tr(corner))
            .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
            .active(move |style| style.bg(hover_bg.opacity(0.8)).text_color(hover_fg))
            // Windows hit-tests the areas itself; Linux needs the clicks.
            .when(cfg!(target_os = "windows"), |this| {
                // UI Automation can't press a hit-test area: press it here.
                this.window_control_area(self.area()).on_a11y_action(accesskit::Action::Click, move |_, window, cx| match self {
                    Caption::Minimize => window.minimize_window(),
                    Caption::Maximize | Caption::Restore => window.zoom_window(),
                    Caption::Close => window.dispatch_action(Box::new(CloseWindow), cx),
                })
            })
            .when(cfg!(target_os = "linux"), |this| {
                this.on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    match self {
                        Caption::Minimize => window.minimize_window(),
                        Caption::Maximize | Caption::Restore => window.zoom_window(),
                        // As on Windows: unsaved files and agents at work ask first.
                        Caption::Close => window.dispatch_action(Box::new(CloseWindow), cx),
                    }
                })
            })
            .child(Icon::new(icon).size(size))
    }
}

/// Minimize, maximize/restore and close, where this window draws its own:
/// not on macOS or the web, and on Linux only when client-side decorated.
pub(crate) fn caption_buttons(window: &Window, cx: &App, t: &Tokens) -> Option<Div> {
    if cfg!(target_os = "macos") || cfg!(target_family = "wasm") {
        return None;
    }
    if cfg!(target_os = "linux") && !matches!(window.window_decorations(), Decorations::Client { .. }) {
        return None;
    }
    let supported = window.window_controls();
    let corner = window_corner_radii(window, cx).top_right;
    let maximize = if window.is_maximized() { Caption::Restore } else { Caption::Maximize };
    Some(
        h_flex()
            .flex_none()
            .h_full()
            .gap(GAP)
            .when(supported.minimize, |this| this.child(Caption::Minimize.render(corner, t)))
            .when(supported.maximize, |this| this.child(maximize.render(corner, t)))
            .child(Caption::Close.render(corner, t)),
    )
}

/// A title bar's own window moves, beyond the `WindowControlArea::Drag` its
/// empty space marks for Windows: double-click to zoom (Linux, macOS), and
/// a press then a move starts a window move where the platform doesn't
/// hit-test (the drag state keyed by `key`, one per bar).
pub(crate) fn window_moves(bar: Stateful<Div>, key: &'static str, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let drag = window.use_keyed_state(key, cx, |_, _| false);
    bar.when(cfg!(target_os = "linux"), |this| this.on_double_click(|_, window, _| window.zoom_window()))
        .when(cfg!(target_os = "macos"), |this| this.on_double_click(|_, window, _| window.titlebar_double_click()))
        .on_mouse_down_out({
            let drag = drag.clone();
            move |_, _, cx| drag.update(cx, |pressed, _| *pressed = false)
        })
        .on_mouse_down(MouseButton::Left, {
            let drag = drag.clone();
            move |_, _, cx| drag.update(cx, |pressed, _| *pressed = true)
        })
        .on_mouse_up(MouseButton::Left, {
            let drag = drag.clone();
            move |_, _, cx| drag.update(cx, |pressed, _| *pressed = false)
        })
        .on_mouse_move(move |_, window, cx| {
            if *drag.read(cx) {
                drag.update(cx, |pressed, _| *pressed = false);
                window.start_window_move();
            }
        })
}

/// The left inset of a title bar's content: clear of the window buttons on
/// macOS (which hides them in full screen), else `LEFT_PAD`.
pub(crate) fn leading_inset(window: &Window) -> Pixels {
    if cfg!(target_os = "macos") && !window.is_fullscreen() { traffic_lights_pad(window.ui_zoom()) } else { LEFT_PAD }
}

/// `TRAFFIC_LIGHTS_PAD` in the pixels of a window drawn at `zoom` (its text
/// size): the buttons keep their size in points, so as many points stay
/// clear beside them at every text size.
fn traffic_lights_pad(zoom: f32) -> Pixels {
    TRAFFIC_LIGHTS_PAD * (1. / zoom)
}

/// Where macOS puts the close button of a window drawn at `zoom`, in
/// points: the strip grows with the zoom and the buttons don't, so they
/// move down to stay centred in it.
pub(crate) fn traffic_lights(zoom: f32) -> Point<Pixels> {
    point(LEFT_PAD, px((HEIGHT_POINTS * zoom - TRAFFIC_LIGHT_HEIGHT) / 2.))
}

/// Centre macOS's window buttons in the title bar at the window's zoom
/// (elsewhere dove draws its own caption buttons).
pub(crate) fn place_window_buttons(window: &Window) {
    let position = traffic_lights(window.ui_zoom());
    #[cfg(target_os = "macos")]
    window.set_traffic_light_position(position);
    #[cfg(not(target_os = "macos"))]
    let _ = position;
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn the_window_buttons_stay_centred_and_clear_at_every_text_size() {
        assert_eq!(traffic_lights(1.), TRAFFIC_LIGHTS);
        assert_eq!(TRAFFIC_LIGHTS.y, px(15.));
        // The buttons' right end, in points (9pt apart, as on macOS 26).
        let buttons_end = 16. + 3. * 14. + 2. * 9.;
        for size in [10., 13., 16., 20.] {
            let zoom = size / 13.;
            // Centred: as much room above the buttons as below, in points.
            let top = f32::from(traffic_lights(zoom).y);
            let strip = HEIGHT_POINTS * zoom;
            assert!((top - (strip - top - TRAFFIC_LIGHT_HEIGHT)).abs() < 1e-3, "size {size}");
            // Clear: the content starts past them, in points; the top bar
            // takes 2 zoomed px back.
            let content = f32::from(traffic_lights_pad(zoom) - px(2.)) * zoom;
            assert!(content > buttons_end + 8., "size {size}: content at {content}pt");
        }
    }
}
