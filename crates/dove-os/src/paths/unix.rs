use std::{
    ffi::OsStr,
    io,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

pub(super) fn program_names(name: &str, _: Option<&OsStr>) -> Vec<String> {
    vec![name.to_owned()]
}

#[cfg(target_os = "macos")]
pub(super) fn is_case_insensitive(path: &Path) -> bool {
    use std::{
        collections::HashMap,
        ffi::CString,
        os::unix::ffi::OsStrExt as _,
        sync::{Mutex, OnceLock},
    };

    static CACHE: OnceLock<Mutex<HashMap<u64, bool>>> = OnceLock::new();

    let meta_of = |candidate: &Path| std::fs::metadata(candidate).or_else(|_| std::fs::symlink_metadata(candidate)).ok();
    let existing = path
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .find_map(|ancestor| meta_of(ancestor).map(|meta| (ancestor, meta.dev())))
        .or_else(|| {
            let fallback = if path.is_absolute() { Path::new("/") } else { Path::new(".") };
            meta_of(fallback).map(|meta| (fallback, meta.dev()))
        });
    let Some((existing, dev)) = existing else {
        return false;
    };
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(&insensitive) = guard.get(&dev)
    {
        return insensitive;
    }
    let insensitive = CString::new(existing.as_os_str().as_bytes()).ok().is_some_and(|c_path| {
        // SAFETY: `c_path` is a valid NUL-terminated path passed to `pathconf`.
        unsafe { libc::pathconf(c_path.as_ptr(), libc::_PC_CASE_SENSITIVE) == 0 }
    });
    if let Ok(mut guard) = cache.lock() {
        guard.insert(dev, insensitive);
    }
    insensitive
}

#[cfg(not(target_os = "macos"))]
pub(super) fn is_case_insensitive(_path: &Path) -> bool {
    false
}

pub(super) fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

pub(super) fn owner_only(options: &mut std::fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt as _;
    options.mode(0o600);
}

pub(super) fn make_executable(path: &Path, mode: Option<u32>) -> io::Result<()> {
    let mode = mode.map(|mode| mode & 0o777).filter(|mode| *mode != 0).unwrap_or(0o755);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

pub(super) fn install_dirs() -> Vec<PathBuf> {
    ["/opt/homebrew/opt/llvm/bin", "/usr/local/opt/llvm/bin", "/usr/local/go/bin", "/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"]
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

pub(super) fn app_roots() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let mut roots = vec![PathBuf::from("/Applications")];
        roots.extend(super::home_dir().map(|home| home.join("Applications")));
        roots
    } else {
        vec![PathBuf::from("/opt"), PathBuf::from("/usr/local")]
    }
}

pub(super) fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|dir| dir.is_absolute()).unwrap_or_else(std::env::temp_dir);
    runtime_dir_in(&base, euid())
}

/// `base` when only `uid` can open it, else its `dove-<uid>` folder.
fn runtime_dir_in(base: &Path, uid: u32) -> PathBuf {
    if std::fs::symlink_metadata(base).is_ok_and(|meta| owner_only_folder(&meta, uid)) {
        base.to_owned()
    } else {
        base.join(format!("dove-{uid}"))
    }
}

pub(super) fn private_dir(dir: &Path) -> io::Result<()> {
    private_dir_for(dir, euid())
}

fn private_dir_for(dir: &Path, uid: u32) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    // The entry itself: a link, even to a folder of the user's, is refused.
    if std::fs::symlink_metadata(dir).is_ok_and(|meta| owner_only_folder(&meta, uid)) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} isn't a folder only you can open (it belongs to another user, is open to others, or is a link); dove keeps its sockets and terminal scripts only in such a folder",
                dir.display()
            ),
        ))
    }
}

fn owner_only_folder(meta: &std::fs::Metadata, uid: u32) -> bool {
    only_owner_opens(meta.is_dir(), meta.uid(), meta.mode(), uid)
}

/// Whether a folder (`is_dir`) owned by `owner` with permission bits `mode`
/// opens for `uid` alone: theirs, with no access for group or others.
fn only_owner_opens(is_dir: bool, owner: u32, mode: u32, uid: u32) -> bool {
    is_dir && owner == uid && mode & 0o077 == 0
}

fn euid() -> u32 {
    // SAFETY: `geteuid` only reads the process's credentials.
    unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder of its own under the temp folder, with `mode`.
    fn scratch(name: &str, mode: u32) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-os-runtime-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    #[test]
    fn only_the_owner_may_open_a_private_folder() {
        assert!(only_owner_opens(true, 501, 0o40700, 501));
        assert!(!only_owner_opens(true, 501, 0o40700, 502), "another user's");
        assert!(!only_owner_opens(true, 501, 0o40750, 501), "open to the group");
        assert!(!only_owner_opens(true, 501, 0o41777, 501), "open to everyone");
        assert!(!only_owner_opens(false, 501, 0o120700, 501), "a link");
    }

    #[test]
    fn a_shared_folder_gets_a_folder_of_the_users_own() {
        let uid = euid();
        let private = scratch("private", 0o700);
        assert_eq!(runtime_dir_in(&private, uid), private);
        let shared = scratch("shared", 0o777);
        let own = runtime_dir_in(&shared, uid);
        assert_eq!(own, shared.join(format!("dove-{uid}")));
        private_dir_for(&own, uid).unwrap();
        assert_eq!(std::fs::symlink_metadata(&own).unwrap().mode() & 0o777, 0o700);
        // Already there and the user's: kept.
        private_dir_for(&own, uid).unwrap();
        // Somebody else's (seen as another uid), open to others, or a link: refused.
        assert!(private_dir_for(&own, uid + 1).is_err());
        assert!(private_dir_for(&shared, uid).is_err());
        let link = shared.join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert!(private_dir_for(&link, uid).is_err());
        std::fs::remove_dir_all(private).unwrap();
        std::fs::remove_dir_all(shared).unwrap();
    }
}
