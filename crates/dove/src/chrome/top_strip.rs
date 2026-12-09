//! The top strip: the dove mark (the button for dove's menu), the
//! breadcrumb path of the focused file, optional extra controls, the layout
//! buttons, the notification bell, the caption buttons, and window dragging.
//! It has no background of its own; it sits on the translucent window.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, InteractiveElementExt as _, Sizable as _,
    badge::Badge,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    window_corner_radii,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{CloseWindow, SplitDown, SplitRight},
    app_menu,
    project::{Notice, NoticeLevel},
    theme::{Tokens, tokens},
};

/// The strip's rhythm: neighbours in the strip sit this far apart. The
/// window's rem is the UI font size, so spacing is spelled in pixels.
const GAP: Pixels = px(8.);
/// Left inset of the mark tile.
const LEFT_PAD: Pixels = px(16.);
/// The strip's height, which macOS's window buttons are centred in.
const STRIP_HEIGHT: f32 = 44.;
/// The height of macOS's window buttons, in points.
const TRAFFIC_LIGHT_HEIGHT: f32 = 14.;
/// Where macOS puts the close button of a dove window: on the strip's left
/// inset, centred in its 44px height. [`traffic_lights`] gives it for a
/// window drawn at another text size.
pub(crate) const TRAFFIC_LIGHTS: Point<Pixels> = point(LEFT_PAD, px((STRIP_HEIGHT - TRAFFIC_LIGHT_HEIGHT) / 2.));
/// The mark tile's inset beside macOS's window buttons, in points: past the
/// three 14px buttons, 9px apart (macOS 26 and later; 6px before), from
/// `TRAFFIC_LIGHTS`, and a 14px gap.
const TRAFFIC_LIGHTS_PAD: Pixels = px(16. + 3. * 14. + 2. * 9. + 14.);
/// The brand tile and the bird inside it.
const MARK_TILE: Pixels = px(20.);
const MARK_RADIUS: Pixels = px(6.);
/// Extra space after the tile, on top of the gaps, before the first crumb.
const MARK_TRAIL: Pixels = px(6.);
/// Breadcrumb separators.
const CHEVRON: Pixels = px(12.);
/// The layout buttons and the bell.
const BUTTON_SIZE: Pixels = px(26.);
const BUTTON_RADIUS: Pixels = px(7.);
const BUTTON_ICON: Pixels = px(15.);
/// Extra space between the bell and the caption buttons, on top of the gaps.
const CAPTION_LEAD: Pixels = px(6.);
/// The same, and the space before the bell, beside extra controls.
const CONTEXT_LEAD: Pixels = px(4.);
/// Caption buttons span the strip's height.
const CAPTION_WIDTH: Pixels = px(46.);

/// The last label's room before the clip (it once grew a pill).
const CRUMB_PAD: Pixels = px(10.);

/// What the top strip shows.
pub struct TopStripInfo {
    /// The path, as labels: the last one in front.
    pub crumbs: Vec<SharedString>,
    pub notices: Vec<Notice>,
    pub unread: usize,
    /// Called when the bell menu opens, to mark notices read.
    pub on_bell: Rc<dyn Fn(&mut App)>,
    pub on_clear: Rc<dyn Fn(&mut App)>,
    /// Extra controls placed before the layout buttons.
    pub right: Vec<AnyElement>,
    /// Show the split buttons (the workspace has a dock to split).
    pub layout_buttons: bool,
}

#[derive(IntoElement)]
pub struct TopStrip {
    info: TopStripInfo,
}

impl TopStrip {
    pub fn new(info: TopStripInfo) -> Self {
        Self { info }
    }
}

/// The dove mark, the button for dove's menu ([`app_menu::mark_menu`]): the
/// one-colour mark on a light tile (`t.mark_bg`) in both themes, as the top
/// bar's. The tile stays where it was: the button grows into the gaps around
/// it.
fn mark(t: &Tokens, window: &mut Window, cx: &mut App) -> impl IntoElement {
    // The menu takes focus on the press that opens it, so what had focus is
    // noted first (capture runs before the trigger's own handler) for its
    // items to act there, and forgotten when it closes.
    let button = window.use_keyed_state("top-strip-mark-button", cx, |_, cx| cx.focus_handle()).read(cx).clone();
    let before = window.use_keyed_state("top-strip-mark-focus", cx, |_, _| None::<FocusHandle>);
    let (note, forget) = (before.clone(), before.clone());
    div()
        .flex_none()
        .mx(-(BUTTON_SIZE - MARK_TILE) * 0.5)
        .capture_any_mouse_down(move |event, window, cx| {
            if event.button == MouseButton::Left {
                let focused = window.focused(cx);
                note.update(cx, |before, _| *before = focused);
            }
        })
        .child(
            Button::new("dove-mark")
                .track_focus(&button)
                .ghost()
                .rounded(BUTTON_RADIUS)
                .w(BUTTON_SIZE)
                .h(BUTTON_SIZE)
                .p_0()
                .tooltip("Menu")
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(MARK_TILE)
                        .rounded(MARK_RADIUS)
                        .bg(t.mark_bg)
                        .child(crate::kit::dove_mark(13.36, crate::kit::Ground::Light)),
                )
                .dropdown_menu(move |menu, window, cx| {
                    let focused = before.read(cx).clone();
                    app_menu::mark_menu(menu, focused, &button, window, cx)
                })
                .on_open_change(move |open, _, cx| {
                    if !open {
                        forget.update(cx, |before, _| *before = None);
                    }
                }),
        )
}

/// A 26px ghost button with a 15px icon in the secondary ink.
fn strip_button(id: &'static str, icon: IconName, tooltip: &'static str, t: &Tokens) -> Button {
    // The icon goes in as a child: `Button::icon` sizes it from the button.
    Button::new(id)
        .ghost()
        .rounded(BUTTON_RADIUS)
        .w(BUTTON_SIZE)
        .h(BUTTON_SIZE)
        .p_0()
        .tooltip(tooltip)
        .child(Icon::new(icon).size(BUTTON_ICON).text_color(t.text_secondary))
}

fn layout_button(
    id: &'static str,
    icon: IconName,
    tooltip: &'static str,
    action: impl Action,
    t: &Tokens,
) -> Button {
    let action: Box<dyn Action> = Box::new(action);
    strip_button(id, icon, tooltip, t)
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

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
        let (hover_bg, hover_fg) = if close {
            (t.danger, t.on_primary)
        } else {
            (t.hover_bg, t.text)
        };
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
    let maximize = if window.is_maximized() {
        Caption::Restore
    } else {
        Caption::Maximize
    };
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
    if cfg!(target_os = "macos") && !window.is_fullscreen() {
        traffic_lights_pad(window.ui_zoom())
    } else {
        LEFT_PAD
    }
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
    point(LEFT_PAD, px((STRIP_HEIGHT * zoom - TRAFFIC_LIGHT_HEIGHT) / 2.))
}

/// Centre macOS's window buttons in the strip at the window's zoom
/// (elsewhere dove draws its own caption buttons).
pub(crate) fn place_window_buttons(window: &Window) {
    let position = traffic_lights(window.ui_zoom());
    #[cfg(target_os = "macos")]
    window.set_traffic_light_position(position);
    #[cfg(not(target_os = "macos"))]
    let _ = position;
}

fn render_crumb(label: SharedString, last: bool, t: &Tokens) -> AnyElement {
    div()
        .whitespace_nowrap()
        .text_size(t.row_size)
        .when(last, |this| this.font_weight(FontWeight::MEDIUM))
        .text_color(if last { t.text } else { t.text_muted })
        .child(label)
        .into_any_element()
}

impl RenderOnce for TopStrip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let TopStripInfo {
            crumbs,
            notices,
            unread,
            on_bell,
            on_clear,
            right,
            layout_buttons,
        } = self.info;
        let notices = Rc::new(notices);
        let contextual = !right.is_empty();
        let last = crumbs.len().saturating_sub(1);

        // Two gaps and the trail put the first label 22px after the mark. The
        // trailing padding keeps the last pill, which grows `CRUMB_PAD` past
        // its label, inside the clip.
        let mut path = h_flex()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .gap(GAP)
            .pl(MARK_TRAIL + GAP)
            .pr(CRUMB_PAD);
        for (ix, crumb) in crumbs.into_iter().enumerate() {
            if ix > 0 {
                path = path.child(
                    Icon::new(IconName::ChevronRight)
                        .size(CHEVRON)
                        .flex_none()
                        .text_color(t.line_number),
                );
            }
            path = path.child(render_crumb(crumb, ix == last, &t));
        }

        let captions = caption_buttons(window, cx, &t);
        let client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        // Set by a press on the strip; the next move drags the window.
        let strip = window_moves(
            h_flex().id("top-strip").flex_none().w_full().h(t.top_strip_height),
            "top-strip-drag",
            window,
            cx,
        );

        let bar = h_flex()
            .id("top-strip-bar")
            .h_full()
            .min_w_0()
            .flex_1()
            .pl(leading_inset(window))
            .gap(GAP)
            .when(!cfg!(target_family = "wasm"), |this| {
                this.window_control_area(WindowControlArea::Drag)
            })
            .when(cfg!(target_os = "linux") && client_decorated, |this| {
                this.on_mouse_down(MouseButton::Right, |event, window, _| {
                    window.show_window_menu(event.position)
                })
            })
            .child(
                h_flex()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .gap(GAP)
                    .child(mark(&t, window, cx))
                    .child(path),
            )
            .child(
                h_flex()
                    .h_full()
                    .flex_none()
                    .gap(GAP)
                    // Flush with the caption buttons' rhythm, else the
                    // mark's inset. Beside extra controls the frames put 4px
                    // (not 6) before the captions, and 4px before the bell.
                    .pr(if captions.is_some() {
                        GAP + if contextual { CONTEXT_LEAD } else { CAPTION_LEAD } + GAP
                    } else {
                        LEFT_PAD
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(right)
                    .when(contextual, |this| this.child(div().flex_none().w(CONTEXT_LEAD)))
                    .when(layout_buttons, |this| {
                        this.child(layout_button(
                            "split-right",
                            IconName::Columns2,
                            concat!("Split right with a terminal (", crate::actions::secondary_name!(), "+\\)"),
                            SplitRight,
                            &t,
                        ))
                        .child(layout_button(
                            "split-down",
                            IconName::Rows2,
                            concat!("Split down with a terminal (", crate::actions::secondary_name!(), "+Shift+\\)"),
                            SplitDown,
                            &t,
                        ))
                    })
                    .child(
                        Badge::new().count(unread).max(99).child(
                            strip_button("bell", IconName::Bell, "Notifications", &t)
                                .dropdown_menu(move |menu, _, cx| {
                                    on_bell(cx);
                                    let t = tokens(cx);
                                    let mut menu = menu.min_w(px(320.)).max_h(px(400.)).scrollable(true);
                                    if notices.is_empty() {
                                        return menu.label("No notifications");
                                    }
                                    for notice in notices.iter().rev() {
                                        let (icon, color) = match notice.level {
                                            NoticeLevel::Info => (IconName::Info, t.text_secondary),
                                            NoticeLevel::Success => (IconName::CircleCheck, t.git_added),
                                            NoticeLevel::Error => (IconName::CircleAlert, t.danger),
                                        };
                                        let text = notice.text.clone();
                                        menu = menu.item(PopupMenuItem::element(move |_, _| {
                                            // Long notices wrap instead of being cut off.
                                            h_flex()
                                                .items_start()
                                                .py(px(5.))
                                                .gap(px(8.))
                                                .max_w(px(420.))
                                                .child(div().pt(px(2.)).child(Icon::new(icon).small().text_color(color)))
                                                .child(div().flex_1().min_w_0().whitespace_normal().child(text.clone()))
                                        }));
                                    }
                                    let on_clear = on_clear.clone();
                                    menu.separator().item(
                                        PopupMenuItem::new("Clear notifications")
                                            .icon(IconName::Trash)
                                            .on_click(move |_, _, cx| on_clear(cx)),
                                    )
                                })
                                .anchor(Anchor::TopRight),
                        ),
                    ),
            );

        strip
            .child(bar)
            .children(captions)
    }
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
            let strip = STRIP_HEIGHT * zoom;
            assert!((top - (strip - top - TRAFFIC_LIGHT_HEIGHT)).abs() < 1e-3, "size {size}");
            // Clear: the content starts past them, in points; the top bar
            // takes 2 zoomed px back.
            let content = f32::from(traffic_lights_pad(zoom) - px(2.)) * zoom;
            assert!(content > buttons_end + 8., "size {size}: content at {content}pt");
        }
    }
}
