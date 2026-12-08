//! A count on the taskbar button or Dock icon.
//!
//! - Windows: an overlay icon on each window's taskbar button
//!   (`ITaskbarList3`), a yellow disc with the count in it.
//! - macOS: the Dock tile's badge (one per app).
//! - Linux: Unity's `LauncherEntry` signal on the session bus (one per app),
//!   which Ubuntu's dock, Dash to Dock and KDE's task manager show.

use raw_window_handle::RawWindowHandle;

use crate::Result;

#[cfg(windows)]
#[path = "badge/windows.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "badge/macos.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "badge/linux.rs"]
mod imp;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod imp {
    use raw_window_handle::RawWindowHandle;

    use crate::{Error, Result};

    pub fn supported() -> bool {
        false
    }

    pub fn set_count(_: RawWindowHandle, _: usize, _: &str) -> Result<()> {
        Err(Error::Unsupported("a taskbar count on this OS"))
    }
}

/// The app's desktop entry (`dove.desktop`), which Linux' docks, the
/// notification daemon and the tray's host know it by.
#[cfg(target_os = "linux")]
pub(crate) const DESKTOP_ENTRY: &str = "dove";

/// Whether the count can show here.
pub fn supported() -> bool {
    imp::supported()
}

/// Put `count` on `window`'s taskbar button (Windows) or the app's Dock
/// icon (macOS, Linux; there `window` is any of the app's); none for 0.
/// `description` is what a screen reader says of it ("3 need you").
pub fn set_count(window: RawWindowHandle, count: usize, description: &str) -> Result<()> {
    imp::set_count(window, count, description)
}

/// What the badge says: nothing, the count, or "9+".
pub fn text(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=9 => Some(count.to_string()),
        _ => Some("9+".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_badge_counts_to_nine() {
        assert_eq!(text(0), None);
        assert_eq!(text(2).as_deref(), Some("2"));
        assert_eq!(text(9).as_deref(), Some("9"));
        assert_eq!(text(12).as_deref(), Some("9+"));
    }
}
