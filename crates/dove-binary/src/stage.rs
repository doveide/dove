//! Files opened from outside a project, copied into the inbox: Zword opens
//! files only under its import roots, and the inbox is one of every
//! server's. Each copy has a folder of its own, removed when the copy is
//! dropped; a debug-info file beside the binary (`app.pdb` for `app.exe`,
//! `app.debug`) comes along, since Zword looks for it there.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

/// Extensions of debug information Zword reads beside a binary.
const DEBUG_INFO: [&str; 2] = ["pdb", "debug"];

/// A copy of a file in the inbox. Dropping it removes the copy.
#[derive(Debug)]
pub struct Staged {
    folder: PathBuf,
    path: PathBuf,
}

impl Staged {
    /// The copy, under the inbox: the path to give Zword.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.folder)
            && error.kind() != io::ErrorKind::NotFound
        {
            log::warn!("binary analysis: could not remove the copy {}: {error}", self.folder.display());
        }
    }
}

/// Copy `source` into a new folder of `inbox`, with the debug information
/// beside it. Reads the whole file: call it off the UI thread.
pub fn stage(inbox: &Path, source: &Path) -> io::Result<Staged> {
    let metadata = fs::metadata(source)?;
    if !metadata.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a file", source.display())));
    }
    let name = source.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path names no file"))?;
    fs::create_dir_all(inbox)?;
    let folder = new_folder(inbox)?;
    // From here on, dropping `staged` removes the folder, on errors too.
    let staged = Staged { path: folder.join(name), folder };
    fs::copy(source, &staged.path)?;
    clear_readonly(&staged.path);
    let source_ext = source.extension().and_then(|ext| ext.to_str());
    for extension in DEBUG_INFO {
        if source_ext.is_some_and(|ext| ext.eq_ignore_ascii_case(extension)) {
            continue;
        }
        let beside = source.with_extension(extension);
        if beside.is_file()
            && let Some(name) = beside.file_name()
        {
            let target = staged.folder.join(name);
            fs::copy(&beside, &target)?;
            clear_readonly(&target);
        }
    }
    Ok(staged)
}

fn clear_readonly(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            let mode = perms.mode();
            if mode & 0o200 == 0 {
                perms.set_mode(mode | 0o200);
                let _ = fs::set_permissions(path, perms);
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                // On Windows, `set_readonly(false)` only clears FILE_ATTRIBUTE_READONLY
                // (without changing ACLs) so staged inbox copies can be deleted.
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
    }
}

/// A folder of `inbox` no other copy uses.
fn new_folder(inbox: &Path) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    loop {
        let mut name = OsString::from(format!("{:x}-{:x}-", std::process::id(), stamp));
        name.push(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
        let folder = inbox.join(name);
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Remove the folders of `inbox` last changed longer than `age` ago: copies
/// a dove that ended without dropping them left behind.
pub(crate) fn sweep(inbox: &Path, age: Duration) {
    if let Some(cutoff) = SystemTime::now().checked_sub(age) {
        sweep_before(inbox, cutoff);
    }
}

fn sweep_before(inbox: &Path, cutoff: SystemTime) {
    let Ok(entries) = fs::read_dir(inbox) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry.metadata().and_then(|metadata| metadata.modified()).is_ok_and(|modified| modified < cutoff);
        if stale && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dove-binary-stage-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_copy_brings_its_debug_info_and_goes_away_when_dropped() {
        let folder = scratch("copy");
        let source = folder.join("app.exe");
        fs::write(&source, b"MZ binary").unwrap();
        fs::write(folder.join("app.pdb"), b"pdb").unwrap();
        fs::write(folder.join("other.pdb"), b"another").unwrap();
        let inbox = folder.join("inbox");

        let staged = stage(&inbox, &source).unwrap();
        assert!(staged.path().starts_with(&inbox));
        assert_eq!(fs::read(staged.path()).unwrap(), b"MZ binary");
        let beside = staged.path().with_extension("pdb");
        assert_eq!(fs::read(&beside).unwrap(), b"pdb");
        assert!(!staged.path().with_file_name("other.pdb").exists());

        let second = stage(&inbox, &source).unwrap();
        assert_ne!(second.path().parent(), staged.path().parent(), "each copy has a folder of its own");

        let copy = staged.path().to_path_buf();
        drop(staged);
        assert!(!copy.exists() && !beside.exists());
        assert!(second.path().exists());
        drop(second);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_folder_is_not_a_file_to_stage() {
        let folder = scratch("folder");
        let error = stage(&folder.join("inbox"), &folder).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn sweeping_keeps_recent_copies() {
        let folder = scratch("sweep");
        let source = folder.join("lib.so");
        fs::write(&source, b"\x7fELF").unwrap();
        let inbox = folder.join("inbox");
        let staged = stage(&inbox, &source).unwrap();
        let hour = Duration::from_secs(3600);
        sweep(&inbox, hour);
        assert!(staged.path().exists());
        sweep_before(&inbox, SystemTime::now() + hour);
        assert!(!staged.path().exists());
        drop(staged);
        fs::remove_dir_all(&folder).unwrap();
    }
}
