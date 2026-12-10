//! Build output: what a build leaves in a project's folder (`build/`,
//! `target/`, `*.o`…). A project's `.gitignore` says what isn't its work;
//! in one without a `.gitignore` nothing does, so these are taken for build
//! output and left out of what a task's branch brings in, unless git
//! already tracks them.

use std::{collections::HashSet, path::Path};

use anyhow::Result;

use crate::cli;

/// Folders a build writes its output to.
pub const FOLDERS: [&str; 7] = ["build", "dist", "out", "target", "node_modules", ".build", ".gradle"];

/// The start of the folders an IDE's CMake builds into (`cmake-build-debug`).
const FOLDER_PREFIX: &str = "cmake-build-";

/// Extensions of what compilers and linkers write.
pub const EXTENSIONS: [&str; 11] = ["o", "obj", "a", "lib", "so", "dylib", "dll", "exe", "pdb", "class", "pyc"];

/// What `path` (relative, with `/`) is build output by: the build folder
/// it is in, as `build/` (`app/build/` for one in a folder), else its
/// extension, as `*.o`. None when it is neither.
pub fn kind(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let (name, folders) = parts.split_last()?;
    if let Some(at) = folders.iter().position(|folder| FOLDERS.contains(folder) || folder.starts_with(FOLDER_PREFIX)) {
        return Some(format!("{}/", folders[..=at].join("/")));
    }
    let (stem, extension) = name.rsplit_once('.')?;
    let extension = extension.to_ascii_lowercase();
    (!stem.is_empty() && EXTENSIONS.contains(&extension.as_str())).then(|| format!("*.{extension}"))
}

/// Whether the worktree at `top` has a `.gitignore` at its top, saying what
/// isn't the work.
pub fn has_gitignore(top: &Path) -> bool {
    top.join(".gitignore").is_file()
}

/// Of `paths` (relative to the top of the worktree at `top`), the build
/// output ([`kind`]) git doesn't track there, when the worktree has no
/// `.gitignore`; none when it has one (it says what is work).
pub fn untracked<'a>(top: &Path, paths: impl IntoIterator<Item = &'a str>) -> Result<Vec<String>> {
    if has_gitignore(top) {
        return Ok(Vec::new());
    }
    let built: Vec<&str> = paths.into_iter().filter(|path| kind(path).is_some()).collect();
    if built.is_empty() {
        return Ok(Vec::new());
    }
    let tracked = cli::git(top, &["ls-files", "-z", "--cached"])?;
    let tracked: HashSet<&str> = tracked.split('\0').filter(|path| !path.is_empty()).collect();
    Ok(built.into_iter().filter(|path| !tracked.contains(path)).map(str::to_owned).collect())
}

/// `paths` as a line saying what they are: "build/ (203 files), *.o (2
/// files)", in the order first seen.
pub fn summary(paths: &[String]) -> String {
    let mut kinds: Vec<(String, usize)> = Vec::new();
    for path in paths {
        let kind = kind(path).unwrap_or_else(|| path.clone());
        match kinds.iter_mut().find(|(seen, _)| *seen == kind) {
            Some((_, count)) => *count += 1,
            None => kinds.push((kind, 1)),
        }
    }
    kinds
        .into_iter()
        .map(|(kind, count)| if count == 1 { format!("{kind} (1 file)") } else { format!("{kind} ({count} files)") })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;

    fn repo(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dove-git-build-output-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("build")).unwrap();
        cli::git(&root, &["init", "-q"]).unwrap();
        fs::write(root.join("build/keep.cmake"), "set(X 1)\n").unwrap();
        cli::git(&root, &["add", "build/keep.cmake"]).unwrap();
        cli::git(&root, &["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-q", "-m", "a"]).unwrap();
        root
    }

    #[test]
    fn build_folders_and_compiler_output_are_build_output() {
        assert_eq!(kind("build/hello").as_deref(), Some("build/"));
        assert_eq!(kind("build/CMakeFiles/x/CMakeCache.txt").as_deref(), Some("build/"));
        assert_eq!(kind("app/node_modules/x/index.js").as_deref(), Some("app/node_modules/"));
        assert_eq!(kind("cmake-build-debug/game").as_deref(), Some("cmake-build-debug/"));
        assert_eq!(kind("src/main.O").as_deref(), Some("*.o"));
        assert_eq!(kind("hello.c"), None);
        assert_eq!(kind("build"), None, "a file named build is no folder");
        assert_eq!(kind("src/build.rs"), None);
        assert_eq!(kind(".o"), None);
    }

    #[test]
    fn untracked_build_output_is_found_only_without_a_gitignore() {
        let root = repo("untracked");
        let paths = ["hello.c", "build/hello", "build/keep.cmake", "hello.o"];
        assert_eq!(untracked(&root, paths).unwrap(), ["build/hello", "hello.o"], "what git tracks stays");
        fs::write(root.join(".gitignore"), "*.tmp\n").unwrap();
        assert!(untracked(&root, paths).unwrap().is_empty(), "a .gitignore says what is work");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_summary_counts_by_folder_and_extension() {
        let paths: Vec<String> = ["build/a", "build/b/c", "x.o", "build/d"].map(str::to_owned).into();
        assert_eq!(summary(&paths), "build/ (3 files), *.o (1 file)");
    }
}
