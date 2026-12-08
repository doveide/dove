//! `NSSound`'s named system sound Glass.

use objc2_app_kit::NSSound;
use objc2_foundation::NSString;

use crate::{Error, Result};

pub fn notice() -> Result<()> {
    let sound = NSSound::soundNamed(&NSString::from_str("Glass")).ok_or(Error::Unsupported("the Glass system sound"))?;
    // Named sounds are kept by AppKit, so it plays on after this returns.
    if !sound.play() {
        return Err(Error::Os("NSSound didn't play".into()));
    }
    Ok(())
}
