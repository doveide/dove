//! An icon in the tray / menu bar / status notifier area, with a menu.
//!
//! - Windows: a notification-area icon (`Shell_NotifyIconW`) talking to a
//!   hidden `DoveTray` window. A left click is [`Event::Open`]; a right click
//!   is [`Event::Menu`] at the cursor, and the app draws its own menu there.
//! - macOS: an `NSStatusItem` in the menu bar whose native menu shows the
//!   status lines and the items ([`Event::Item`]).
//! - Linux: a StatusNotifierItem (KDE, and GNOME with the AppIndicator
//!   extension); activating it is [`Event::Open`], its menu the same as
//!   macOS'. Without a StatusNotifierWatcher on the session bus there is no
//!   tray: [`supported`] is false.
//!
//! On macOS the app itself also stays in the Dock with no window open
//! ([`lives_in_dock`]).

use crate::Result;

#[cfg(windows)]
#[path = "tray/windows.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "tray/macos.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "tray/linux.rs"]
mod imp;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod imp {
    use super::{Event, Menu};
    use crate::{Error, Result};

    pub struct Tray;

    pub fn supported() -> bool {
        false
    }

    impl Tray {
        pub fn new(_: &'static [u8], _: &str, _: &Menu, _: Box<dyn Fn(Event) + Send + Sync>) -> Result<Self> {
            Err(Error::Unsupported("a tray on this OS"))
        }
        pub fn update(&mut self, _: &str, _: &Menu) -> Result<()> {
            Ok(())
        }
    }
}

/// What the tray's icon or menu asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// A click on the icon (Windows' left click, Linux' activation).
    Open,
    /// The menu, which the app draws itself, its right edge and bottom at
    /// the cursor (`x`, `y` in screen pixels; `scale` pixels per point).
    /// Windows only: elsewhere the OS shows [`Menu`] itself.
    Menu { x: i32, y: i32, scale: f32 },
    /// The [`Menu::items`] entry at this index was chosen.
    Item(usize),
}

/// The tray's menu, where the OS draws it (macOS, Linux): the status lines
/// (greyed, not clickable), a separator, then the items.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Menu {
    pub lines: Vec<String>,
    pub items: Vec<String>,
}

/// Whether this OS session has a tray (Linux: a StatusNotifierWatcher).
pub fn supported() -> bool {
    imp::supported()
}

/// Whether the app stays in the Dock with no window open, as Mac apps do:
/// there "stays in the Dock" is what keeping it running looks like.
pub const fn lives_in_dock() -> bool {
    cfg!(target_os = "macos")
}

/// The app's icon in the tray. Dropping it takes the icon away.
pub struct Tray(imp::Tray);

impl Tray {
    /// Show the icon with `tooltip` and `menu`. `icon_png` is the picture
    /// on macOS and Linux; Windows shows the executable's own icon. Events
    /// arrive on the UI thread (Windows, macOS) or a D-Bus thread (Linux).
    pub fn new(icon_png: &'static [u8], tooltip: &str, menu: &Menu, on_event: impl Fn(Event) + Send + Sync + 'static) -> Result<Self> {
        imp::Tray::new(icon_png, tooltip, menu, Box::new(on_event)).map(Tray)
    }

    /// New words under the icon and in its menu.
    pub fn update(&mut self, tooltip: &str, menu: &Menu) -> Result<()> {
        self.0.update(tooltip, menu)
    }
}
