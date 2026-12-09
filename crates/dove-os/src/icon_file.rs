//! Pictures dove hands to another program by path (the notification and
//! tray icons): kept in a folder only this user can open, `XDG_RUNTIME_DIR`
//! when set, else `dove-<uid>` in the temporary folder.

use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

/// The folder: `XDG_RUNTIME_DIR` (the user's own), else `dove-<uid>` in
/// the temporary folder.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "Linux's notifications and tray use it; elsewhere only its tests are built")
)]
pub(crate) fn dir() -> io::Result<PathBuf> {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(dir) => Ok(dir),
        None => own_dir(&std::env::temp_dir().join(format!("dove-{}", uid()))),
    }
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and can't fail.
    unsafe { libc::getuid() }
}

/// `path` as a folder of this user's that nobody else can open: made so
/// when missing, refused when it is anything else.
pub(crate) fn own_dir(path: &Path) -> io::Result<PathBuf> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} isn't a folder only this user can open", path.display())));
    }
    Ok(path.to_owned())
}

/// `bytes` as `name` in `folder`, written anew unless it already holds
/// them: through a new file moved into place, so whatever was at the name
/// before is replaced, not written through.
pub(crate) fn write(folder: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let path = folder.join(name);
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) && fs::read(&path).is_ok_and(|held| held == bytes) {
        return Ok(path);
    }
    let fresh = folder.join(format!(".{name}.{}", std::process::id()));
    let _ = fs::remove_file(&fresh);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&fresh)
        .and_then(|mut file| io::Write::write_all(&mut file, bytes))
        .and_then(|()| fs::rename(&fresh, &path));
    if written.is_err() {
        let _ = fs::remove_file(&fresh);
    }
    written.map(|()| path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn icons_go_in_a_folder_only_this_user_opens_and_replace_what_was_there() {
        let base = std::env::temp_dir().join(format!("dove-icon-file-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let folder = own_dir(&base.join("own")).unwrap();
        assert_eq!(fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);

        // A name taken by a link: the link is replaced, its target untouched.
        let target = base.join("target");
        fs::write(&target, b"kept").unwrap();
        std::os::unix::fs::symlink(&target, folder.join("icon.png")).unwrap();
        let path = write(&folder, "icon.png", b"png").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"kept");
        assert_eq!(fs::read(&path).unwrap(), b"png");
        assert!(!fs::symlink_metadata(&path).unwrap().file_type().is_symlink());

        // A folder others can open isn't used.
        let open = base.join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(own_dir(&open).is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
