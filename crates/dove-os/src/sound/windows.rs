//! user32's `MessageBeep`; the `windows` crate's binding needs a feature
//! (Win32_System_Diagnostics_Debug) nothing else builds.

use crate::Result;

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBeep(kind: u32) -> i32;
}

/// MB_ICONASTERISK: the system's "information" sound.
const ASTERISK: u32 = 0x40;

pub fn notice() -> Result<()> {
    // SAFETY: MessageBeep takes a sound type and only queues the sound.
    if unsafe { MessageBeep(ASTERISK) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
