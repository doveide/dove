//! The window icon that follows dove's theme.
//!
//! The Windows exe embeds `dove-dark.ico` (cream bird on dark) as resource 1,
//! which is what Explorer, pinned shortcuts and GPUI's window class show.
//! Once a window is open, [`attach`] gives it the variant for dove's theme
//! (Ivory: `dove-light.ico`, Dusk: `dove-dark.ico`), kept sized for its DPI,
//! and [`set_light`] switches every open window when the theme changes
//! (`dove_os::window::attach_icons`). macOS shows the app bundle's icon and
//! Linux desktops the desktop entry's: there these do nothing.

use dove_os::window::{self, Icons, Op};

static ICONS: Icons = Icons {
    // Ink bird on ivory, for Ivory.
    light: include_bytes!("../../../assets/brand/dove-light.ico"),
    // Cream bird on dark, for Dusk.
    dark: include_bytes!("../../../assets/brand/dove-dark.ico"),
};

/// Give `window` the icon for a light (`true`) or dark theme.
pub fn attach(window: &gpui_kit::Window, light: bool) {
    if !window::supported(Op::IconTheme) {
        return;
    }
    // Fully qualified: `Window::window_handle` is also an inherent method.
    let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window) else {
        return;
    };
    if let Err(err) = window::attach_icons(handle.as_raw(), &ICONS, light) {
        log::warn!("window icon: {err}");
    }
}

/// Switch every attached window to the icon for a light (`true`) or dark theme.
pub fn set_light(light: bool) {
    if window::supported(Op::IconTheme)
        && let Err(err) = window::set_icon_theme(light)
    {
        log::warn!("window icon: {err}");
    }
}
