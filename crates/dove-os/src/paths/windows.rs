use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

/// The extensions `CreateProcess` runs without a shell of its own (`.cmd`
/// and `.bat` through cmd, which std's `Command` does for them).
const RUNNABLE: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// The file names `name` may have as a program: with each runnable
/// `PATHEXT` extension, in `PATHEXT`'s order (`.COM;.EXE;.BAT;.CMD` when it
/// is unset), after `name` itself when it already has an extension.
pub(super) fn program_names(name: &str, pathext: Option<&OsStr>) -> Vec<String> {
    let own = std::env::var_os("PATHEXT");
    let pathext = pathext.or(own.as_deref()).map(OsStr::to_string_lossy);
    let pathext = pathext.as_deref().filter(|list| !list.trim().is_empty()).unwrap_or(".COM;.EXE;.BAT;.CMD");
    let mut names = Vec::new();
    if Path::new(name).extension().is_some() {
        names.push(name.to_owned());
    }
    for extension in pathext.split(';').map(str::trim) {
        if RUNNABLE.iter().any(|runnable| runnable.eq_ignore_ascii_case(extension)) {
            let candidate = format!("{name}{}", extension.to_ascii_lowercase());
            if !names.iter().any(|seen| seen.eq_ignore_ascii_case(&candidate)) {
                names.push(candidate);
            }
        }
    }
    names
}

pub(super) fn is_case_insensitive(_path: &Path) -> bool {
    true
}

pub(super) fn is_executable(path: &Path) -> bool {
    path.is_file()
}

pub(super) fn sync_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

/// The profile's folders are the user's: a new file inherits that.
pub(super) fn owner_only(_: &mut std::fs::OpenOptions) {}

pub(super) fn make_executable(_: &Path, _: Option<u32>) -> io::Result<()> {
    Ok(())
}

fn program_files() -> PathBuf {
    std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
}

pub(super) fn install_dirs() -> Vec<PathBuf> {
    let program_files = program_files();
    [r"LLVM\bin", r"CMake\bin", r"Go\bin", "nodejs", "dotnet"].into_iter().map(|folder| program_files.join(folder)).collect()
}

pub(super) fn app_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(dir) = std::env::var_os(var).filter(|dir| !dir.is_empty()).map(PathBuf::from)
            && !roots.iter().any(|seen| super::same_path(seen, &dir))
        {
            roots.push(dir);
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty()) {
        roots.push(PathBuf::from(local).join("Programs"));
    }
    roots
}
