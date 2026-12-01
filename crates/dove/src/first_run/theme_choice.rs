//! The theme picked on the first run: Dusk, Ivory, or whichever of them
//! matches the system's light or dark appearance ("Match Windows").
//!
//! `settings.json` stores it in `theme` as `"Dusk"`, `"Ivory"` or
//! `"System"`. Picking Dusk or Ivory anywhere else (the settings sheet, the
//! palette) stores that name, which ends following the system.

use gpui_kit::*;

use crate::{
    settings::Settings,
    theme::{self, ThemeId},
    win_icon,
};

/// The stored name of "Match Windows".
pub const SYSTEM: &str = "System";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    Dusk,
    Ivory,
    /// Follow the system's light or dark appearance.
    System,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::Dusk, ThemeChoice::Ivory, ThemeChoice::System];

    /// The choice stored in `settings.theme`: Dusk when nothing (or an
    /// unknown name) is stored, as dove has always started.
    pub fn from_setting(stored: Option<&str>) -> Self {
        match stored {
            Some(SYSTEM) => ThemeChoice::System,
            Some(name) => match ThemeId::from_name(name) {
                Some(ThemeId::Ivory) => ThemeChoice::Ivory,
                _ => ThemeChoice::Dusk,
            },
            None => ThemeChoice::Dusk,
        }
    }

    /// The value stored in `settings.theme`.
    pub fn setting(self) -> &'static str {
        match self {
            ThemeChoice::Dusk => ThemeId::Dusk.name(),
            ThemeChoice::Ivory => ThemeId::Ivory.name(),
            ThemeChoice::System => SYSTEM,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeChoice::Dusk => "Dusk",
            ThemeChoice::Ivory => "Ivory",
            ThemeChoice::System => {
                if cfg!(windows) {
                    "Match Windows"
                } else {
                    "Match system"
                }
            }
        }
    }

    /// The theme to draw with under the system `appearance`.
    pub fn resolve(self, appearance: WindowAppearance) -> ThemeId {
        match self {
            ThemeChoice::Dusk => ThemeId::Dusk,
            ThemeChoice::Ivory => ThemeId::Ivory,
            ThemeChoice::System => match appearance {
                WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeId::Ivory,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeId::Dusk,
            },
        }
    }
}

/// The theme to start with for the stored `settings.theme`.
pub fn startup_theme(stored: Option<&str>, cx: &App) -> ThemeId {
    ThemeChoice::from_setting(stored).resolve(cx.window_appearance())
}

/// Switch the window to `id`: dove's tokens and the taskbar icon.
pub fn apply_theme(id: ThemeId, cx: &mut App) {
    if theme::active_theme(cx) != id {
        theme::apply(id, cx);
    }
    win_icon::set_light(id == ThemeId::Ivory);
}

/// While the stored theme is "System", follow `window`'s appearance as the
/// system switches between light and dark.
pub fn follow_system(window: &Window) {
    window
        .observe_window_appearance(|window, cx| {
            if ThemeChoice::from_setting(Settings::load().theme.as_deref()) == ThemeChoice::System {
                apply_theme(ThemeChoice::System.resolve(window.appearance()), cx);
            }
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    #[test]
    fn stored_names_round_trip() {
        for choice in ThemeChoice::ALL {
            assert_eq!(ThemeChoice::from_setting(Some(choice.setting())), choice);
        }
        assert_eq!(ThemeChoice::from_setting(None), ThemeChoice::Dusk);
        assert_eq!(ThemeChoice::from_setting(Some("Dove Light")), ThemeChoice::Ivory);
        assert_eq!(ThemeChoice::from_setting(Some("Solarized")), ThemeChoice::Dusk);
    }

    #[test]
    fn system_follows_the_appearance() {
        assert_eq!(ThemeChoice::System.resolve(WindowAppearance::Light), ThemeId::Ivory);
        assert_eq!(ThemeChoice::System.resolve(WindowAppearance::VibrantDark), ThemeId::Dusk);
        assert_eq!(ThemeChoice::Ivory.resolve(WindowAppearance::Dark), ThemeId::Ivory);
    }
}
