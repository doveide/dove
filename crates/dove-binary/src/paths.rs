//! Where dove keeps binary analysis: `dove/binary` in the machine-local data
//! folder (`%LOCALAPPDATA%`, `~/.local/share`, `~/Library/Application
//! Support`; under `DOVE_HOME` when that is set).
//!
//! - `store`: Zword's store, the imported binaries' snapshots and every
//!   analysis of them, with the names, comments and types saved for them.
//! - `inbox`: copies of files opened from outside a project ([`crate::stage`]).
//! - `state`: Zword's installation key and registry, which authenticate the
//!   store's records (Zword's own per-user state folder is not used).
//! - `patches`: patched copies as Zword writes them, before dove moves each
//!   to the folder the user picked.
//! - `media`: textures and sounds of a disc decoded as pictures and audio,
//!   for the image viewer and the computer's player.

use std::path::{Path, PathBuf};

/// `<local data>/dove/binary`; under the temporary folder when there is no
/// data folder.
pub fn root() -> PathBuf {
    dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join("binary")
}

/// The store in the binary analysis folder `root`.
pub fn store(root: &Path) -> PathBuf {
    root.join("store")
}

/// The inbox in the binary analysis folder `root`.
pub fn inbox(root: &Path) -> PathBuf {
    root.join("inbox")
}

/// Zword's state folder in the binary analysis folder `root`.
pub fn state(root: &Path) -> PathBuf {
    root.join("state")
}

/// Where patched copies are written in the binary analysis folder `root`.
pub fn patches(root: &Path) -> PathBuf {
    root.join("patches")
}

/// Where decoded textures and sounds are written in the binary analysis
/// folder `root`.
pub fn media(root: &Path) -> PathBuf {
    root.join("media")
}
