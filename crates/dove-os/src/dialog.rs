//! Native file open dialog with an optional starting folder.
//!
//! GPUI's `prompt_for_paths` has no initial-directory option (so macOS and
//! Windows reopen whichever folder was last browsed across projects) and opens
//! `NSOpenPanel` modelessly on macOS. This module roots the panel in
//! `directory` and presents it modal to `owner` when available.

use std::path::PathBuf;

use crate::Result;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(windows)]
use windows as os;

pub type Handle = raw_window_handle::RawWindowHandle;

/// What paths the open dialog lets the user pick.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    /// Folder the panel starts in, when it exists.
    pub directory: Option<PathBuf>,
    pub files: bool,
    pub directories: bool,
    pub multiple: bool,
    /// Label for the confirm button (e.g. `"Attach"`).
    pub prompt: Option<String>,
}

/// Whether this OS provides a native open dialog with a starting folder.
pub fn supported() -> bool {
    os::supported()
}

/// Present the native open dialog and pass the chosen paths (or `None` on
/// cancel) to `done`.
///
/// Must be called from the UI / main thread.
pub fn open_paths(owner: Option<Handle>, options: OpenOptions, done: impl FnOnce(Result<Option<Vec<PathBuf>>>) + Send + 'static) {
    os::open_paths(owner, options, Box::new(done));
}
