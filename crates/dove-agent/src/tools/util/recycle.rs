//! A file an agent deletes goes to the Recycle Bin (the Trash on macOS and
//! Linux), so the user can get it back from there as well as with Undo in
//! the task. Where it can't go there, and in tests (which must not fill the
//! user's trash), it is removed.

use std::{io, path::Path};

/// Move the file at `path` to the trash (remove it where there is none).
pub fn recycle(path: &Path) -> io::Result<()> {
    if cfg!(test) {
        return std::fs::remove_file(path);
    }
    dove_os::trash::trash(path, dove_os::trash::Otherwise::Delete).map_err(|error| match error {
        dove_os::Error::Io(error) => error,
        other => io::Error::other(other),
    })
}
