//! Text size (the gear popover's stepper, Settings › Appearance › Interface
//! text size, Ctrl + / Ctrl − / Ctrl 0 anywhere): the whole window drawn
//! larger or smaller at once. dove's UI is written at the design's sizes
//! (13pt text), so the size applies as a zoom of every dove window
//! (`Window::set_ui_zoom`, a vendor patch): 14pt draws everything 14/13
//! as large.

use gpui_kit::*;
use serde_json::json;

use crate::{
    actions::{DecreaseTextSize, IncreaseTextSize, ResetTextSize},
    chrome::top_strip,
    projects::ProjectShell,
    settings::store::{self, Changed, Scope},
};

/// The setting (declared on the Appearance page).
pub const SETTING: &str = "appearance.ui_text_size";
/// The design's size: no zoom.
pub const DEFAULT: f32 = 13.;
pub const MIN: f32 = 10.;
pub const MAX: f32 = 20.;

/// The dove windows the size applies to: those showing projects (not the
/// desktop dock or floating cards).
#[derive(Default)]
struct Windows(Vec<AnyWindowHandle>);

impl Global for Windows {}

/// `size` kept within what the stepper offers, in whole points.
fn clamp(size: f32) -> f32 {
    size.round().clamp(MIN, MAX)
}

/// The zoom a text size draws the window at.
pub fn zoom(size: f32) -> f32 {
    clamp(size) / DEFAULT
}

/// The text size in use.
pub fn current(_cx: &App) -> f32 {
    let size: f32 = store::get(SETTING, None);
    if size > 0. { clamp(size) } else { DEFAULT }
}

/// Set the text size (clamped), save it and apply it to every window now.
pub fn set(size: f32, cx: &mut App) {
    let size = clamp(size);
    let value = (size != DEFAULT).then(|| json!(size as i64));
    store::set(SETTING, &Scope::User, value, cx);
    apply_all(cx);
}

/// One point larger (`delta` 1) or smaller (-1).
pub fn step(delta: f32, cx: &mut App) {
    set(current(cx) + delta, cx);
}

/// Every dove window at the size in use. Deferred: a key or a click that
/// changes the size runs while its own window is being updated.
pub fn apply_all(cx: &mut App) {
    cx.defer(|cx| {
        let zoom = zoom(current(cx));
        let open = cx.windows();
        let windows = &mut cx.default_global::<Windows>().0;
        windows.retain(|handle| open.contains(handle));
        for handle in windows.clone() {
            let _ = handle.update(cx, |_, window, cx| apply(window, zoom, cx));
        }
    });
}

/// `window` drawn at `zoom`, macOS's window buttons centred in its top
/// strip at that size.
fn apply(window: &mut Window, zoom: f32, cx: &mut App) {
    window.set_ui_zoom(zoom, cx);
    top_strip::place_window_buttons(window);
}

/// Ctrl + / Ctrl − / Ctrl 0 anywhere; each new project window opens at the
/// size; a change written anywhere (the settings page, settings.json)
/// applies at once.
pub fn init(cx: &mut App) {
    cx.on_action(|_: &IncreaseTextSize, cx| step(1., cx));
    cx.on_action(|_: &DecreaseTextSize, cx| step(-1., cx));
    cx.on_action(|_: &ResetTextSize, cx| set(DEFAULT, cx));
    cx.observe_new::<ProjectShell>(|_, window, cx| {
        if let Some(window) = window {
            cx.default_global::<Windows>().0.push(window.window_handle());
            apply(window, zoom(current(cx)), cx);
        }
    })
    .detach();
    cx.observe_global::<Changed>(apply_all).detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn the_size_stays_in_whole_points_between_the_ends() {
        assert_eq!(clamp(13.4), 13.);
        assert_eq!(clamp(25.), MAX);
        assert_eq!(clamp(2.), MIN);
        assert_eq!(zoom(13.), 1.);
        assert_eq!(zoom(26.), MAX / DEFAULT);
        assert!((zoom(14.) - 14. / 13.).abs() < 1e-6);
    }
}
