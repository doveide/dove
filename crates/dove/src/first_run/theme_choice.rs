//! The theme picked on the first run: Dark, Light, or whichever of them
//! matches the system's light or dark appearance ("Match Windows").
//!
//! `settings.jsonc` stores `appearance.theme` as `"dark"`, `"light"`,
//! `"system"`, a custom theme ID, or `{ "mode", "dark", "light" }`.

use gpui_kit::*;

use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    Dark,
    Light,
    /// Follow the system's light or dark appearance.
    System,
}

impl ThemeChoice {
    /// The value stored in `appearance.theme` for the basic 3-way choice.
    pub fn setting(self) -> &'static str {
        match self {
            ThemeChoice::Dark => "dark",
            ThemeChoice::Light => "light",
            ThemeChoice::System => "system",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeChoice::Dark => "Dark",
            ThemeChoice::Light => "Light",
            ThemeChoice::System => {
                if cfg!(windows) {
                    "Match Windows"
                } else {
                    "Match system"
                }
            }
        }
    }

    /// Resolve this 3-way choice to a built-in [`ThemeKey`] under `appearance`.
    #[cfg(test)]
    pub fn resolve(self, appearance: WindowAppearance) -> theme::ThemeKey {
        match self {
            ThemeChoice::Dark => theme::ThemeKey::dark(),
            ThemeChoice::Light => theme::ThemeKey::light(),
            ThemeChoice::System => match theme::appearance_from_window(appearance) {
                theme::Appearance::Light => theme::ThemeKey::light(),
                theme::Appearance::Dark => theme::ThemeKey::dark(),
            },
        }
    }
}

/// While `appearance.theme` is in `"system"` mode, follow `window`'s appearance
/// as the OS switches between light and dark, resolving the configured dark and
/// light theme slots automatically.
pub fn follow_system(window: &Window) {
    window
        .observe_window_appearance(|window, cx| {
            theme::on_os_appearance_changed(window.appearance(), cx);
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn system_follows_the_appearance() {
        assert_eq!(ThemeChoice::System.resolve(WindowAppearance::Light), theme::ThemeKey::light());
        assert_eq!(ThemeChoice::System.resolve(WindowAppearance::VibrantDark), theme::ThemeKey::dark());
        assert_eq!(ThemeChoice::Light.resolve(WindowAppearance::Dark), theme::ThemeKey::light());
    }
}
