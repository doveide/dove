//! A file an agent deletes goes to the Recycle Bin on Windows, so the user
//! can get it back from there as well as with Undo in the task. Elsewhere,
//! and in tests (which must not fill the user's Recycle Bin), it is removed.

use std::{io, path::Path};

/// Move the file at `path` to the Recycle Bin (remove it where there is
/// none).
#[cfg(all(windows, not(test)))]
pub fn recycle(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;

    use windows::{
        Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW},
        core::PCWSTR,
    };

    // The shell takes neither `\\?\` paths nor relative ones.
    let path = std::path::absolute(path)?;
    let text = path.as_os_str().to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    // A list of paths, each ended by a NUL, the list by another.
    let mut from: Vec<u16> = std::ffi::OsStr::new(text).encode_wide().collect();
    from.extend([0, 0]);
    let flags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI;
    let mut operation = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()), fFlags: flags.0 as u16, ..Default::default() };
    // SAFETY: `operation` points at `from`, which outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 || operation.fAnyOperationsAborted.as_bool() {
        // A drive without a Recycle Bin, or the shell refused: delete it as
        // the call asked.
        return std::fs::remove_file(&path);
    }
    Ok(())
}

/// Remove the file at `path`.
#[cfg(any(not(windows), test))]
pub fn recycle(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path)
}
