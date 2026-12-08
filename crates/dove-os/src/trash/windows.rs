use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt as _, path::Path};

use windows_sys::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
};

use super::Otherwise;
use crate::{Error, Result};

/// `SHFileOperationW` with undo: the shell moves it to the Recycle Bin, and
/// where there is none deletes it for good (asking first for
/// [`Otherwise::Ask`]).
pub(super) fn trash(path: &Path, otherwise: Otherwise) -> Result<()> {
    // The shell takes no `\\?\` paths (and the caller made it absolute).
    let text = path.as_os_str().to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    // A list of paths, each ended by a NUL, the list by another.
    let mut from: Vec<u16> = OsStr::new(text).encode_wide().collect();
    from.extend([0, 0]);
    let mut flags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI;
    if otherwise == Otherwise::Ask {
        flags |= FOF_WANTNUKEWARNING;
    }
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: flags as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `operation` points at `from`, which outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 {
        return Err(Error::Os(format!("the shell could not move it (error {code:#x})")));
    }
    if operation.fAnyOperationsAborted != 0 {
        return Err(Error::Io(io::Error::new(io::ErrorKind::Interrupted, "it was not moved")));
    }
    Ok(())
}
