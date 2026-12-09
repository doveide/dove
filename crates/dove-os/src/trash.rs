//! Moving files to the Recycle Bin, the Finder Trash or the freedesktop Trash.

use std::path::Path;

use crate::Result;

#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(all(unix, not(target_os = "macos")))]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(windows)]
use windows as imp;

/// Where [`trash`] moves items, as the system names it.
pub const NAME: &str = if cfg!(windows) { "the Recycle Bin" } else { "the Trash" };

/// What happens to an item that can't go to the trash (a drive without a
/// Recycle Bin, a volume without a Trash folder, the system refusing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Otherwise {
    /// It is deleted for good, without asking (an agent's delete, which its
    /// own Undo can bring back).
    Delete,
    /// Windows asks the user before deleting it for good; elsewhere it stays
    /// and [`trash`] fails.
    Ask,
}

/// Move `path` (a file, or a folder with everything in it) to the trash:
/// the Recycle Bin on Windows, the Finder's Trash on macOS, the freedesktop
/// Trash (`~/.local/share/Trash`, or the volume's `.Trash-$uid`) elsewhere.
pub fn trash(path: &Path, otherwise: Otherwise) -> Result<()> {
    let path = std::path::absolute(path)?;
    match imp::trash(&path, otherwise) {
        Err(err) if otherwise == Otherwise::Delete && path.symlink_metadata().is_ok() => {
            log::debug!("{} can't take {}, deleting it: {err}", NAME, path.display());
            if path.is_dir() {
                std::fs::remove_dir_all(&path)?
            } else {
                std::fs::remove_file(&path)?
            }
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the fallback is tested: a real trash must not fill up with test
    /// files. A path that doesn't exist fails either way.
    #[test]
    fn a_missing_item_is_an_error() {
        let missing = std::env::temp_dir().join(format!("dove-os-trash-missing-{}", std::process::id()));
        assert!(trash(&missing, Otherwise::Delete).is_err());
    }
}
