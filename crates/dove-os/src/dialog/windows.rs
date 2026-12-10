use std::path::{Path, PathBuf};

use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        UI::Shell::{
            FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
            SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, HSTRING},
};

use super::{Handle, OpenOptions};
use crate::{Error, Result};

pub fn supported() -> bool {
    true
}

pub fn open_paths(owner: Option<Handle>, options: OpenOptions, done: Box<dyn FnOnce(Result<Option<Vec<PathBuf>>>) + Send>) {
    let owner_hwnd = owner.and_then(|handle| match handle {
        Handle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    });
    // Run the modal COM dialog on a worker thread so the UI thread keeps
    // pumping messages for the owner window while the dialog is open.
    std::thread::spawn(move || {
        done(run_dialog(owner_hwnd, options));
    });
}

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: paired with a successful `CoInitializeEx` on the same thread.
        unsafe { CoUninitialize() };
    }
}

fn os(what: &str, error: impl std::fmt::Display) -> Error {
    Error::Os(format!("{what}: {error}"))
}

/// Strip the Win32 `\\?\` extended-length prefix that `canonicalize` adds,
/// which `SHCreateItemFromParsingName` does not accept.
fn shell_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(plain) = text.strip_prefix(r"\\?\") {
        plain.to_owned()
    } else {
        text.into_owned()
    }
}

fn run_dialog(owner_hwnd: Option<isize>, options: OpenOptions) -> Result<Option<Vec<PathBuf>>> {
    // SAFETY: worker thread dedicated to this dialog; `ComGuard` balances initialization.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let _com = hr.is_ok().then_some(ComGuard);

    // SAFETY: COM is initialized on this thread.
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL) }.map_err(|error| os("FileOpenDialog", error))?;

    let mut flags = FOS_FILEMUSTEXIST;
    if options.multiple {
        flags |= FOS_ALLOWMULTISELECT;
    }
    // Win32's `FOS_PICKFOLDERS` restricts selection exclusively to folders.
    if options.directories && !options.files {
        flags |= FOS_PICKFOLDERS;
    }

    // SAFETY: `dialog` is a valid `IFileOpenDialog`.
    unsafe {
        dialog.SetOptions(flags).map_err(|error| os("SetOptions", error))?;
        if let Some(dir) = options.directory.filter(|dir| dir.is_dir()) {
            let resolved = dir.canonicalize().unwrap_or(dir);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(shell_path(&resolved)), None) {
                let _ = dialog.SetFolder(&item);
            }
        }
        if let Some(prompt) = options.prompt.as_deref() {
            dialog.SetOkButtonLabel(&HSTRING::from(prompt)).map_err(|error| os("SetOkButtonLabel", error))?;
        }
        let owner = owner_hwnd.map(|raw| HWND(raw as *mut _));
        if let Err(error) = dialog.Show(owner) {
            if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(os("FileOpenDialog::Show", error));
        }
    }

    // SAFETY: `Show` succeeded so `GetResults` returns the chosen items.
    let results = unsafe { dialog.GetResults() }.map_err(|error| os("GetResults", error))?;
    let count = unsafe { results.GetCount() }.map_err(|error| os("GetCount", error))?;
    if count == 0 {
        return Ok(None);
    }

    let mut paths = Vec::with_capacity(count as usize);
    for ix in 0..count {
        // SAFETY: `ix < count`; free the COM-allocated string returned by `GetDisplayName`.
        let item = unsafe { results.GetItemAt(ix) }.map_err(|error| os("GetItemAt", error))?;
        let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.map_err(|error| os("GetDisplayName", error))?;
        let text = unsafe { pwstr.to_string() };
        unsafe { CoTaskMemFree(Some(pwstr.0 as _)) };
        let text = text.map_err(|error| os("display name UTF-16", error))?;
        paths.push(PathBuf::from(text));
    }
    Ok(Some(paths))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::shell_path;

    #[test]
    fn strips_extended_length_prefixes_for_shell_items() {
        assert_eq!(shell_path(Path::new(r"\\?\C:\dev\project")), r"C:\dev\project");
        assert_eq!(shell_path(Path::new(r"\\?\UNC\server\share\dir")), r"\\server\share\dir");
        assert_eq!(shell_path(Path::new(r"C:\dev\project")), r"C:\dev\project");
    }
}
