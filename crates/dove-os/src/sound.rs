//! The notice sound: the system's "information" sound (Windows'
//! `MessageBeep`), macOS' Glass, the freedesktop theme's
//! `message-new-instant` (through libcanberra's `canberra-gtk-play`, else
//! PulseAudio's / PipeWire's `paplay`).

use crate::Result;

#[cfg(windows)]
#[path = "sound/windows.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "sound/macos.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "sound/linux.rs"]
mod imp;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod imp {
    use crate::{Error, Result};

    pub fn notice() -> Result<()> {
        Err(Error::Unsupported("a notice sound on this OS"))
    }
}

/// Play the notice sound; it plays on while this returns.
pub fn notice() -> Result<()> {
    imp::notice()
}
