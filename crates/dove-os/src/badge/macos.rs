//! The Dock tile's badge, one per app.

use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSString;
use raw_window_handle::RawWindowHandle;

use crate::{Error, Result};

pub fn supported() -> bool {
    true
}

pub fn set_count(_window: RawWindowHandle, count: usize, _description: &str) -> Result<()> {
    let mtm = MainThreadMarker::new().ok_or_else(|| Error::Os("the Dock badge is set on the main thread".into()))?;
    let label = super::text(count).map(|text| NSString::from_str(&text));
    NSApplication::sharedApplication(mtm).dockTile().setBadgeLabel(label.as_deref());
    Ok(())
}
