//! dove's folders (from dove-home), finding programs on PATH, executable bits, and comparing paths the way the file system does.

use std::{
    borrow::Cow,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

pub use dove_home::{config_dir, data_dir, data_local_dir, home_dir};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
use windows as imp;

/// Whether the file system is always case-insensitive at compile time
/// (Windows). On macOS, case sensitivity varies per volume — use
/// [`is_case_insensitive`] when a path is available.
pub const CASE_INSENSITIVE: bool = cfg!(windows);

/// Whether the volume holding `path` ignores letter case in names: always
/// `true` on Windows, queried from the volume via `pathconf(_PC_CASE_SENSITIVE)`
/// on macOS (cached per device), and `false` elsewhere.
pub fn is_case_insensitive(path: &Path) -> bool {
    imp::is_case_insensitive(path)
}

/// Whether paths are spelled the Windows way: a drive (`C:`) or a
/// `\\server\share` first, `\` separating as well as `/`. The bash there
/// (Git Bash, MSYS) also writes `C:\x` as `/c/x` and has a `/tmp` of its own.
pub const DRIVES: bool = cfg!(windows);

/// `text` (a path's spelling) as the file system compares it: lower case
/// where case doesn't count, unchanged elsewhere.
pub fn fold_case(text: impl Into<String>) -> String {
    let text = text.into();
    if CASE_INSENSITIVE { text.to_lowercase() } else { text }
}

/// `text` folded according to whether the volume holding `path` ignores case.
pub fn fold_case_for(path: &Path, text: impl Into<String>) -> String {
    let text = text.into();
    if is_case_insensitive(path) { text.to_lowercase() } else { text }
}

/// [`fold_case`] for ASCII letters only, so byte offsets into the folded
/// text are offsets into the original.
pub fn fold_ascii_case(text: impl Into<String>) -> String {
    let mut text = text.into();
    if CASE_INSENSITIVE {
        text.make_ascii_lowercase();
    }
    text
}

/// [`fold_case_for`] for ASCII letters only, so byte offsets into the folded
/// text are offsets into the original.
pub fn fold_ascii_case_for(path: &Path, text: impl Into<String>) -> String {
    let mut text = text.into();
    if is_case_insensitive(path) {
        text.make_ascii_lowercase();
    }
    text
}

/// Whether two spellings are the same name to the file system (ASCII letters
/// in either case where case doesn't count).
pub fn same_text(a: impl AsRef<[u8]>, b: impl AsRef<[u8]>) -> bool {
    let (a, b) = (a.as_ref(), b.as_ref());
    if CASE_INSENSITIVE { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Whether two spellings are the same name on the volume holding `path`.
pub fn same_text_for(path: &Path, a: impl AsRef<[u8]>, b: impl AsRef<[u8]>) -> bool {
    let (a, b) = (a.as_ref(), b.as_ref());
    if is_case_insensitive(path) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// `path` as the file system tells paths apart: this OS's separators, no
/// trailing separator, lower case where the volume ignores case. Equal keys
/// name the same item (apart from links and `..`).
pub fn path_key(path: &Path) -> PathBuf {
    if DRIVES {
        return PathBuf::from(text_key(path));
    }
    // Components drop a trailing `/`, doubled ones and `.`.
    let normalized: PathBuf = path.components().collect();
    if is_case_insensitive(path) { PathBuf::from(normalized.to_string_lossy().to_lowercase()) } else { normalized }
}

/// [`path_key`] as text, on Windows.
fn text_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while key.len() > 1 && key.ends_with('\\') && !key.ends_with(":\\") {
        key.pop();
    }
    key
}

/// Whether `a` and `b` name the same item, spelled as they are: separators,
/// a trailing separator and (where the volume ignores it) case don't matter.
pub fn same_path(a: &Path, b: &Path) -> bool {
    if DRIVES {
        return text_key(a) == text_key(b);
    }
    a == b || (is_case_insensitive(a) && is_case_insensitive(b) && path_key(a) == path_key(b))
}

/// Whether `path` is `root` or inside it, compared as [`same_path`] does.
pub fn within(root: &Path, path: &Path) -> bool {
    if DRIVES {
        let (root, path) = (text_key(root), text_key(path));
        return path.strip_prefix(&root).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\') || root.ends_with('\\'));
    }
    path.starts_with(root) || (is_case_insensitive(root) && is_case_insensitive(path) && path_key(path).starts_with(path_key(root)))
}

/// `text` with `\` turned into `/` where `\` separates (Windows); unchanged
/// elsewhere, where `\` is a character of a name.
pub fn forward_slashes(text: &str) -> Cow<'_, str> {
    if DRIVES && text.contains('\\') { Cow::Owned(text.replace('\\', "/")) } else { Cow::Borrowed(text) }
}

/// `path` with this OS's separator (`\` on Windows, where tools mix both).
pub fn native_separators(path: &Path) -> Cow<'_, Path> {
    if DRIVES && path.as_os_str().as_encoded_bytes().contains(&b'/') {
        Cow::Owned(PathBuf::from(path.to_string_lossy().replace('/', "\\")))
    } else {
        Cow::Borrowed(path)
    }
}

/// The verbatim (`\\?\`) spelling of a long Windows path, which lifts the
/// 260-character limit; `None` elsewhere or when it would not help.
pub fn long_path(path: &Path) -> Option<PathBuf> {
    if !DRIVES || !path.is_absolute() {
        return None;
    }
    let text = path.to_string_lossy();
    if text.len() < 248 || text.starts_with(r"\\?\") {
        return None;
    }
    let native = text.replace('/', "\\");
    Some(PathBuf::from(match native.strip_prefix(r"\\") {
        Some(unc) => format!(r"\\?\UNC\{unc}"),
        None => format!(r"\\?\{native}"),
    }))
}

/// Git Bash's `/c` or `/c/...` (any drive letter) as `C:/...`; `None` for
/// any other spelling and off Windows, where `/c` is a real folder.
pub fn from_msys(raw: &str) -> Option<String> {
    if !DRIVES {
        return None;
    }
    let rest = raw.strip_prefix('/')?;
    let mut chars = rest.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    let tail = chars.as_str();
    if !(tail.is_empty() || tail.starts_with('/')) {
        return None;
    }
    Some(format!("{}:/{}", letter.to_ascii_uppercase(), tail.trim_start_matches('/')))
}

/// Why the file system won't take `name` (one path component) as a file
/// name, or `None` when it will. Windows refuses `<>:"|?*`, a trailing dot
/// or space (it would drop them) and device names (`CON`, `COM1`...);
/// elsewhere only `/` and NUL, which callers never pass.
pub fn reserved_name(name: &str) -> Option<String> {
    if !DRIVES {
        return None;
    }
    if let Some(bad) = name.chars().find(|ch| matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*')) {
        return Some(format!("A name can't contain {bad}"));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("A name can't end with a dot or a space".into());
    }
    let device = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((device.starts_with("COM") || device.starts_with("LPT"))
            && device.len() == 4
            && device.as_bytes()[3].is_ascii_digit()
            && device.as_bytes()[3] != b'0');
    reserved.then(|| format!("“{device}” is reserved by Windows"))
}

/// `name` as a program file: `name.exe` on Windows, `name` elsewhere.
pub fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The folders on `PATH`, in order.
pub fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH").map(|path| split(&path)).unwrap_or_default()
}

fn split(path: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(path).filter(|dir| !dir.as_os_str().is_empty()).collect()
}

/// The usual install folders of compilers and tools, for a GUI started
/// before an installer changed `PATH` (or by launchd, with a short one):
/// cargo's and Go's bins, then `Program Files\{LLVM,CMake,Go,nodejs,dotnet}`
/// on Windows, Homebrew's and `/usr/local`'s elsewhere.
pub fn install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME") {
        dirs.push(PathBuf::from(cargo_home).join("bin"));
    }
    if let Some(gobin) = std::env::var_os("GOBIN") {
        dirs.push(PathBuf::from(gobin));
    }
    if let Some(gopath) = std::env::var_os("GOPATH") {
        dirs.extend(split(&gopath).into_iter().map(|dir| dir.join("bin")));
    }
    if let Some(home) = home_dir() {
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join("go").join("bin"));
    }
    dirs.extend(imp::install_dirs());
    dirs.retain(|dir| !dir.as_os_str().is_empty());
    dirs
}

/// `PATH`, with missing [`install_dirs`] inserted before `/usr/bin` (so
/// Homebrew LLVM etc. beat Apple's `/usr/bin` shims when `PATH` starts with
/// `/usr/bin`), each folder once.
pub fn program_dirs() -> Vec<PathBuf> {
    merge_program_dirs(path_dirs(), install_dirs())
}

fn merge_program_dirs(path: Vec<PathBuf>, install: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut unique: Vec<PathBuf> = Vec::new();
    let push_unique = |list: &mut Vec<PathBuf>, dir: PathBuf| {
        if !list.iter().any(|seen| same_path(seen, &dir)) {
            list.push(dir);
        }
    };
    let usr_bin = Path::new("/usr/bin");
    let mut inserted_install = false;
    for dir in path {
        if !inserted_install && same_path(&dir, usr_bin) {
            inserted_install = true;
            for extra in &install {
                if !same_path(extra, usr_bin) {
                    push_unique(&mut unique, extra.clone());
                }
            }
        }
        push_unique(&mut unique, dir);
    }
    for extra in install {
        push_unique(&mut unique, extra);
    }
    unique
}

/// The first program `name` on `PATH`. On Windows `name` gets `PATHEXT`'s
/// extensions that start without a shell (`.exe`, `.com`, `.cmd`, `.bat`),
/// so `npx` finds `npx.cmd`; elsewhere the file must be executable.
pub fn which(name: &str) -> Option<PathBuf> {
    which_in(name, path_dirs())
}

/// [`which`] on `PATH`, then in the usual install folders ([`program_dirs`]).
pub fn find_program(name: &str) -> Option<PathBuf> {
    which_in(name, program_dirs())
}

/// [`which`] over `path`, a `PATH`-style list (a child's own `PATH`), with
/// `pathext` (its own `PATHEXT`, else this process's) on Windows.
pub fn which_on(name: &str, path: &OsStr, pathext: Option<&OsStr>) -> Option<PathBuf> {
    let names = imp::program_names(name, pathext);
    split(path).into_iter().find_map(|dir| program_in(&dir, &names))
}

/// The first program `name` in `dirs`.
pub fn which_in<P: AsRef<Path>>(name: &str, dirs: impl IntoIterator<Item = P>) -> Option<PathBuf> {
    programs_in(name, dirs).next()
}

/// Every program `name` in `dirs`, in order: for a caller that skips some
/// (a Store stub, a rustup proxy without its component).
pub fn programs_in<P: AsRef<Path>>(name: &str, dirs: impl IntoIterator<Item = P>) -> impl Iterator<Item = PathBuf> {
    let names = imp::program_names(name, None);
    dirs.into_iter().filter_map(move |dir| program_in(dir.as_ref(), &names))
}

fn program_in(dir: &Path, names: &[String]) -> Option<PathBuf> {
    names.iter().map(|name| dir.join(name)).find(|candidate| is_executable(candidate))
}

/// Whether `path` is a file this OS will run: any file on Windows (the
/// extension decides how), a file with an execute bit elsewhere.
pub fn is_executable(path: &Path) -> bool {
    imp::is_executable(path)
}

/// Files `options` creates are the user's alone (`rw-------`) where files
/// have permission bits; on Windows a file in the user's profile already is.
pub fn owner_only(options: &mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions {
    imp::owner_only(options);
    options
}

/// Create `dir` (and any missing parents) and restrict `dir` to the current
/// user (`0700`) on Unix.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Restrict an existing file to the current user (`0600`) on Unix.
pub fn set_owner_only(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Make what was created or renamed in `dir` last through a crash, where
/// a folder can be synced (Unix); Windows commits a folder's entries with
/// the files.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    imp::sync_dir(dir)
}

/// The folder for this user's sockets and short-lived scripts:
/// `XDG_RUNTIME_DIR`, else the temporary folder, when only the user can
/// open it (as both usually are; the temporary folder is per user on
/// macOS); else a `dove-<uid>` folder in it. [`private_dir`] makes it.
#[cfg(unix)]
pub(crate) fn runtime_dir() -> PathBuf {
    imp::runtime_dir()
}

/// Make `dir` when it is missing, as a folder only this user can open, and
/// check that it is one: the user's own, closed to everyone else, and not a
/// link to somewhere else.
#[cfg(unix)]
pub(crate) fn private_dir(dir: &Path) -> io::Result<()> {
    imp::private_dir(dir)
}

/// Give `path` execute permission where files have one: `mode` (from an
/// archive) when it has any bits, else `rwxr-xr-x`. Nothing to do on
/// Windows.
pub fn make_executable(path: &Path, mode: Option<u32>) -> io::Result<()> {
    imp::make_executable(path, mode)
}

/// The places applications install themselves, for finding one by its
/// file below them: `%ProgramFiles%`, `%ProgramFiles(x86)%` and
/// `%LOCALAPPDATA%` (and its `Programs`) on Windows; `/Applications` and
/// `~/Applications` on macOS; `/opt` and `/usr/local` elsewhere.
pub fn app_roots() -> Vec<PathBuf> {
    imp::app_roots()
}

/// Where command-line tools (gcloud, gh...) keep their settings:
/// `%APPDATA%` on Windows, `~/.config` elsewhere (macOS too: they follow the
/// XDG layout there). Under `DOVE_HOME` when it is set.
pub fn tools_config_dir() -> Option<PathBuf> {
    if DRIVES { config_dir() } else { home_dir().map(|home| home.join(".config")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder of its own under the temp folder.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-os-paths-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn program(dir: &Path, file: &str) -> PathBuf {
        let path = dir.join(file);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        make_executable(&path, None).unwrap();
        path
    }

    #[test]
    fn which_finds_the_first_program_in_order() {
        let root = scratch("which");
        let (first, second) = (root.join("first"), root.join("second"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let tool = program(&second, &exe("tool"));
        assert_eq!(which_in("tool", [&first, &second]), Some(tool.clone()));
        let earlier = program(&first, &exe("tool"));
        assert_eq!(which_in("tool", [&first, &second]), Some(earlier.clone()));
        assert_eq!(programs_in("tool", [&first, &second]).collect::<Vec<_>>(), [earlier, tool]);
        assert_eq!(which_in("missing", [&first, &second]), None);
        let path = std::env::join_paths([&first, &second]).unwrap();
        assert!(which_on("tool", &path, None).is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn which_adds_runnable_extensions_on_windows() {
        let root = scratch("pathext");
        let script = program(&root, "npx.cmd");
        program(&root, "npx.js");
        assert_eq!(which_in("npx", [&root]), Some(script.clone()));
        assert_eq!(which_on("npx", root.as_os_str(), Some(OsStr::new(".JS;.CMD"))), Some(script.clone()));
        assert_eq!(which_in("npx.cmd", [&root]), Some(script));
        // A file without an extension doesn't run on Windows.
        program(&root, "bare");
        assert_eq!(which_in("bare", [&root]), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn which_skips_files_without_an_execute_bit() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = scratch("modes");
        let path = program(&root, "tool");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(which_in("tool", [&root]), None);
        make_executable(&path, Some(0o100_700)).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(which_in("tool", [&root]), Some(path));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn path_keys_fold_where_the_file_system_does() {
        if DRIVES {
            assert!(is_case_insensitive(Path::new("C:/Work")));
            assert_eq!(path_key(Path::new("C:/Work/Kestrel/")), Path::new(r"c:\work\kestrel"));
            assert_eq!(path_key(Path::new(r"C:\")), Path::new(r"c:\"));
            assert!(same_path(Path::new(r"C:\A\B"), Path::new("c:/a/b/")));
            assert!(same_text("ÄB", "Äb"));
            assert_eq!(fold_case("ÄB"), "äb");
            assert_eq!(fold_ascii_case("ÄB"), "Äb");
            assert!(within(Path::new("C:/work"), Path::new(r"c:\WORK\a.rs")));
            assert!(within(Path::new(r"C:\"), Path::new(r"c:\work")));
        } else {
            let root_insensitive = is_case_insensitive(Path::new("/"));
            assert_eq!(path_key(Path::new("/Work//Kestrel/")), Path::new(if root_insensitive { "/work/kestrel" } else { "/Work/Kestrel" }));
            assert_eq!(path_key(Path::new("/")), Path::new("/"));
            assert!(same_path(Path::new("/a/b/"), Path::new("/a/b")));
            assert_eq!(same_path(Path::new("/A/b"), Path::new("/a/b")), root_insensitive);
            assert!(!same_text("AB", "Ab"));
            assert_eq!(fold_case("ÄB"), "ÄB");
            assert_eq!(same_text_for(Path::new("/"), "AB", "Ab"), root_insensitive);
            assert_eq!(fold_case_for(Path::new("/"), "ÄB"), if root_insensitive { "äb" } else { "ÄB" });
            assert_eq!(fold_ascii_case_for(Path::new("/"), "ÄB"), if root_insensitive { "Äb" } else { "ÄB" });
            assert!(within(Path::new("/work"), Path::new("/work/a.rs")));
            assert_eq!(within(Path::new("/work"), Path::new("/WORK/a.rs")), root_insensitive);
        }
        assert!(!within(Path::new("/work"), Path::new("/workshop")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_path_comparisons_match_the_temp_volume_case_sensitivity() {
        let root = scratch("macos-case");
        let lower = root.join("hello.txt");
        let upper = root.join("HELLO.TXT");
        std::fs::write(&lower, "x").unwrap();
        let disk_ignores_case = std::fs::metadata(&upper).is_ok();
        assert_eq!(is_case_insensitive(&root), disk_ignores_case);
        assert_eq!(same_path(&lower, &upper), disk_ignores_case);
        assert!(within(&root, &root.join("SUB").join("file.rs")));
        let upper_root = PathBuf::from(root.to_string_lossy().to_uppercase());
        assert_eq!(within(&root, &upper_root.join("file.rs")), disk_ignores_case);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn windows_spellings_apply_only_on_windows() {
        if DRIVES {
            assert_eq!(from_msys("/c/Users/me").as_deref(), Some("C:/Users/me"));
            assert_eq!(from_msys("/d").as_deref(), Some("D:/"));
            assert_eq!(from_msys("/cd/x"), None);
            assert_eq!(forward_slashes(r"a\b"), "a/b");
            assert_eq!(native_separators(Path::new("a/b")), Path::new(r"a\b"));
            assert_eq!(reserved_name("com1.txt").as_deref(), Some("“COM1” is reserved by Windows"));
            assert!(reserved_name("a?").is_some());
            assert!(reserved_name("a.").is_some());
            assert_eq!(reserved_name("com0"), None);
            let long = format!("C:/{}", "a".repeat(260));
            assert!(long_path(Path::new(&long)).unwrap().to_string_lossy().starts_with(r"\\?\C:\"));
        } else {
            assert_eq!(from_msys("/c/Users/me"), None);
            assert_eq!(forward_slashes(r"a\b"), r"a\b");
            assert_eq!(reserved_name("con"), None);
            assert_eq!(long_path(Path::new(&format!("/{}", "a".repeat(300)))), None);
        }
        assert_eq!(reserved_name("main.rs"), None);
    }

    #[test]
    fn missing_install_dirs_precede_usr_bin_without_reordering_explicit_path() {
        let merged = merge_program_dirs(
            vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
            vec![PathBuf::from("/opt/homebrew/opt/llvm/bin"), PathBuf::from("/usr/bin")],
        );
        assert_eq!(merged, [PathBuf::from("/opt/homebrew/opt/llvm/bin"), PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);

        let custom = merge_program_dirs(
            vec![PathBuf::from("/my/bin"), PathBuf::from("/usr/bin")],
            vec![PathBuf::from("/opt/homebrew/opt/llvm/bin")],
        );
        assert_eq!(custom, [PathBuf::from("/my/bin"), PathBuf::from("/opt/homebrew/opt/llvm/bin"), PathBuf::from("/usr/bin")]);
    }
}
