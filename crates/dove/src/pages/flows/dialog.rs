//! The Flows dialogs over the window (Add a flow, Restore a version, the
//! merge of a flow both sides changed, a shared flow's first run): one at a
//! time, drawn by the workspace once a frame wherever it was opened from,
//! on a dimmed backdrop under the top bar.

use gpui_kit::*;

use crate::theme::tokens;

/// What a dialog does when it goes, however it goes (×, Esc, a click
/// outside, Cancel, another dialog in its place).
pub(crate) type OnClose = Box<dyn FnOnce(&mut App)>;

struct Open {
    window: AnyWindowHandle,
    view: AnyView,
    width: Pixels,
    top: Pixels,
    on_close: Option<OnClose>,
}

#[derive(Default)]
struct OpenDialog(Option<Open>);

impl Global for OpenDialog {}

/// Show `view` as the dialog of `window`, `width` wide, `top` below the top bar.
pub(crate) fn show(view: AnyView, width: f32, top: f32, window: &mut Window, cx: &mut App) {
    show_closing(view, width, top, None, window, cx);
}

/// [`show`], `on_close` run when it goes.
pub(crate) fn show_closing(view: AnyView, width: f32, top: f32, on_close: Option<OnClose>, window: &mut Window, cx: &mut App) {
    let open = Open { window: window.window_handle(), view, width: px(width), top: px(top), on_close };
    let before = cx.default_global::<OpenDialog>().0.replace(open);
    if let Some(on_close) = before.and_then(|before| before.on_close) {
        on_close(cx);
    }
    cx.refresh_windows();
}

/// Close the dialog.
pub(crate) fn close(cx: &mut App) {
    let Some(open) = cx.default_global::<OpenDialog>().0.take() else { return };
    if let Some(on_close) = open.on_close {
        on_close(cx);
    }
    cx.refresh_windows();
}

/// Whether a dialog is open over `window`.
pub fn is_open(window: &Window, cx: &App) -> bool {
    cx.try_global::<OpenDialog>().and_then(|open| open.0.as_ref()).is_some_and(|open| open.window == window.window_handle())
}

/// The open dialog, over `window` when it was opened there.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let open = cx.try_global::<OpenDialog>()?.0.as_ref().filter(|open| open.window == window.window_handle())?;
    let t = tokens(cx);
    Some(
        div()
            .id("flows-dialog-backdrop")
            .absolute()
            .top(crate::shell::top_bar::HEIGHT)
            .left_0()
            .right_0()
            .bottom_0()
            .bg(gpui_kit::black().opacity(0.5))
            .flex()
            .justify_center()
            .items_start()
            // Never past the window's bottom: a tall dialog scrolls its body.
            .pt(open.top)
            .pb(px(16.))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| close(cx))
            .child(
                div()
                    .id("flows-dialog")
                    .flex()
                    .flex_col()
                    .max_h_full()
                    .w(open.width)
                    .rounded(px(14.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.veil(0x1f))
                    .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
                    .overflow_hidden()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_key_down(|event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                            cx.stop_propagation();
                            close(cx);
                        }
                    })
                    .child(open.view.clone()),
            )
            .into_any_element(),
    )
}

/// A dialog's title row: icon, words, ×.
pub(crate) fn head(icon: gpui_kit::assets::IconName, title: impl Into<SharedString>, cx: &App) -> Div {
    head_with(icon, 12., None, title, 15., cx)
}

/// [`head`] with the icon's size and colour (`None`: the words') and the words' size.
pub(crate) fn head_with(
    icon: gpui_kit::assets::IconName,
    icon_size: f32,
    icon_color: Option<Hsla>,
    title: impl Into<SharedString>,
    title_size: f32,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .h(px(52.))
        .pl(px(18.))
        .pr(px(14.))
        .border_b_1()
        .border_color(t.veil(0x0f))
        .child(gpui_kit::component::Icon::new(icon).size(px(icon_size)).text_color(icon_color.unwrap_or(t.text)))
        .child(div().flex_1().text_size(px(title_size)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.into()))
        .child(
            div()
                .id("flows-dialog-close")
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x0f)))
                .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::X).size(px(14.)).text_color(t.text_muted))
                .on_click(|_, _, cx| close(cx)),
        )
}
