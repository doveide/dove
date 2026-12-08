use std::io;

use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE},
    },
    core::w,
};
use winreg::{
    RegKey, RegValue,
    enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, RegType},
};

use super::Installed;
use crate::{Error, Result};

/// The user's own variables, `Path` among them.
const ENVIRONMENT: &str = "Environment";

pub(super) fn install(_name: &str) -> Result<Option<Installed>> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or(Error::Unsupported("a program without a folder"))?.to_path_buf();
    let on_path = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|entry| crate::paths::same_path(&entry, &dir)));
    if !on_path {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(ENVIRONMENT, KEY_READ | KEY_WRITE)?;
        let (path, vtype) = match key.get_raw_value("Path") {
            Ok(value) => (from_wide(&value.bytes), value.vtype),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (String::new(), RegType::REG_EXPAND_SZ),
            Err(err) => return Err(err.into()),
        };
        if let Some(path) = with_entry(&path, &dir.to_string_lossy()) {
            // Entries like `%USERPROFILE%\bin` stay unexpanded.
            let vtype = if matches!(vtype, RegType::REG_SZ) { RegType::REG_SZ } else { RegType::REG_EXPAND_SZ };
            key.set_raw_value("Path", &RegValue { bytes: to_wide(&path), vtype })?;
            announce();
        }
    }
    Ok(Some(Installed { at: dir, on_path: true }))
}

/// Tell running programs (Explorer, which starts new terminals) that the
/// environment changed. One that doesn't answer is skipped.
fn announce() {
    // SAFETY: a broadcast with a static string; nothing is written back.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("Environment").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            5000,
            None,
        );
    }
}

/// `path` (a `;`-separated PATH) with `dir` added at its end; `None` when
/// an entry names `dir` already (case and a trailing `\` aside).
fn with_entry(path: &str, dir: &str) -> Option<String> {
    let key = |entry: &str| entry.trim().trim_end_matches(['\\', '/']).to_lowercase();
    let wanted = key(dir);
    if path.split(';').any(|entry| key(entry) == wanted) {
        return None;
    }
    Some(match path {
        "" => dir.to_owned(),
        _ if path.ends_with(';') => format!("{path}{dir}"),
        _ => format!("{path};{dir}"),
    })
}

/// A registry string: UTF-16 with a closing NUL (or several).
fn from_wide(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
    let end = units.iter().rposition(|&unit| unit != 0).map_or(0, |last| last + 1);
    String::from_utf16_lossy(&units[..end])
}

fn to_wide(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_joins_the_path_once() {
        let dir = r"C:\Program Files\dove";
        assert_eq!(with_entry("", dir).as_deref(), Some(dir));
        assert_eq!(with_entry(r"C:\bin", dir).as_deref(), Some(r"C:\bin;C:\Program Files\dove"));
        assert_eq!(with_entry(r"C:\bin;", dir).as_deref(), Some(r"C:\bin;C:\Program Files\dove"));
        assert_eq!(with_entry(r"C:\bin;c:\program files\DOVE\;%USERPROFILE%\x", dir), None);
    }

    #[test]
    fn registry_strings_round_trip() {
        let text = "C:\\bin;%USERPROFILE%\\é";
        assert_eq!(from_wide(&to_wide(text)), text);
        assert_eq!(from_wide(&[]), "");
    }
}
