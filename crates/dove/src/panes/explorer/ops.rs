//! The Files panel's file operations without its UI: the folder a new item
//! goes into, whether a typed name can be used, creating nested paths,
//! copies, and where open files go when a rename moves them.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The longest name Windows (and most file systems) take for one item.
const MAX_NAME: usize = 255;

/// The folder a New file or New folder goes into: the folder clicked, the
/// folder of the file clicked, or `root` (the panel's empty area, or a file
/// whose folder is outside it).
pub(crate) fn target_folder(clicked: Option<(&Path, bool)>, root: &Path) -> PathBuf {
    match clicked {
        Some((path, true)) => path.to_path_buf(),
        Some((path, false)) => path.parent().filter(|parent| parent.starts_with(root)).unwrap_or(root).to_path_buf(),
        None => root.to_path_buf(),
    }
}

/// Where the name typed into `parent`'s field leads, or why it can't be used.
///
/// Without `current` (a new item) the name may be a path (`src/a/b.rs`, with
/// `/` or `\`) whose missing folders [`create`] makes. With `current` (the
/// item being renamed) it is one name, and `current`'s own name, in any case,
/// is no clash: the answer is then `current` itself, or the case change.
pub(crate) fn resolve_name(typed: &str, parent: &Path, current: Option<&Path>) -> Result<PathBuf, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type a name".into());
    }
    let parts: Vec<&str> = typed.split(['/', '\\']).collect();
    if current.is_some() && parts.len() > 1 {
        return Err("A name can't contain / or \\".into());
    }
    let mut path = parent.to_path_buf();
    for (ix, part) in parts.iter().enumerate() {
        let part = part.trim();
        check_part(part)?;
        path.push(part);
        let last = ix + 1 == parts.len();
        if !last && path.exists() && !path.is_dir() {
            return Err(format!("“{}” is a file, not a folder", shown(parent, &path)));
        }
    }
    if let Some(current) = current
        && same_entry(&path, current)
    {
        return Ok(path);
    }
    if path.exists() {
        return Err(format!("“{}” already exists here", shown(parent, &path)));
    }
    Ok(path)
}

/// Whether `path` and `current` refer to the same directory entry: matches by
/// OS path rules, and on Unix also checks whether a case-only rename resolves
/// to the same inode (e.g. macOS case-insensitive APFS volumes).
fn same_entry(path: &Path, current: &Path) -> bool {
    dove_os::paths::same_path(path, current) || same_case_folded_inode(path, current)
}

#[cfg(unix)]
fn same_case_folded_inode(path: &Path, current: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let same_case_folded_name = path
        .file_name()
        .zip(current.file_name())
        .is_some_and(|(a, b)| a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase());
    same_case_folded_name
        && matches!(
            (fs::symlink_metadata(path), fs::symlink_metadata(current)),
            (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino()
        )
}

#[cfg(not(unix))]
fn same_case_folded_inode(_path: &Path, _current: &Path) -> bool {
    false
}

/// Why one name of a path can't be used.
fn check_part(part: &str) -> Result<(), String> {
    if part.is_empty() {
        return Err("Each part of the path needs a name".into());
    }
    if part == "." || part == ".." {
        return Err(format!("“{part}” can't be a name"));
    }
    if part.chars().count() > MAX_NAME {
        return Err(format!("A name can be {MAX_NAME} characters at most"));
    }
    if part.chars().any(char::is_control) {
        return Err("A name can't contain control characters".into());
    }
    if let Some(why) = dove_os::paths::reserved_name(part) {
        return Err(why);
    }
    Ok(())
}

/// `path` as typed below `parent`, with `/`.
fn shown(parent: &Path, path: &Path) -> String {
    path.strip_prefix(parent).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// Create the file (empty) or folder at `path`, and the folders missing
/// above it. Fails when something is there already.
pub(crate) fn create(path: &Path, folder: bool) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if folder { fs::create_dir(path) } else { fs::OpenOptions::new().write(true).create_new(true).open(path).map(drop) }
}

/// Where a copy of `path` goes, beside it: `name copy.ext`, then
/// `name copy 2.ext`, and so on, the first `exists` says is free. A folder's
/// name is kept whole, dots and all.
pub(crate) fn copy_path(path: &Path, is_dir: bool, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if !is_dir && dot > 0 => name.split_at(dot),
        _ => (name.as_str(), ""),
    };
    let parent = path.parent().unwrap_or(Path::new(""));
    (1..)
        .map(|n| match n {
            1 => parent.join(format!("{stem} copy{extension}")),
            n => parent.join(format!("{stem} copy {n}{extension}")),
        })
        .find(|candidate| !exists(candidate))
        .expect("an unbounded range has a free name")
}

/// Copy the file at `from` to `to`, or the folder with everything in it.
/// Fails when `to` exists.
pub(crate) fn copy_recursive(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if to.exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the copy's name is taken"));
        }
        fs::copy(from, to).map(drop)
    }
}

/// Where `path` is once `from` was renamed to `to`: `to`, or the same place
/// under it. `None` when `path` is neither `from` nor inside it.
pub(crate) fn moved(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })
}

/// How many bytes of `name` a rename selects first: up to the extension of
/// a file (all of a dotfile like `.gitignore`), the whole of a folder's.
pub(crate) fn stem_len(name: &str, is_dir: bool) -> usize {
    match name.rfind('.') {
        Some(dot) if !is_dir && dot > 0 => dot,
        _ => name.len(),
    }
}

/// Whether `path` is inside another of `paths`: it goes with that folder,
/// so delete, move and copy leave it out.
pub(crate) fn inside_another<'a>(path: &Path, paths: impl IntoIterator<Item = &'a Path>) -> bool {
    paths.into_iter().any(|other| other != path && path.starts_with(other))
}

/// Where each of `paths` goes when dragged into `folder` (`from`, `to`),
/// leaving out those already there or inside another of `paths`; or why the move can't happen: a folder
/// into itself or one of its own folders, or a name `folder` already has
/// (`exists` says which paths are taken).
pub(crate) fn move_plan(paths: &[PathBuf], folder: &Path, exists: impl Fn(&Path) -> bool) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut plan = Vec::new();
    for path in paths {
        let name = path.file_name().ok_or_else(|| "The project folder can't be moved.".to_string())?;
        if folder.starts_with(path) {
            return Err(format!("{} can't go into itself.", name.to_string_lossy()));
        }
        if path.parent() == Some(folder) || inside_another(path, paths.iter().map(PathBuf::as_path)) {
            continue;
        }
        let to = folder.join(name);
        if exists(&to) || plan.iter().any(|(_, taken): &(PathBuf, PathBuf)| *taken == to) {
            let into = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            return Err(format!("{into} already has {}.", name.to_string_lossy()));
        }
        plan.push((path.clone(), to));
    }
    Ok(plan)
}

/// Where each of `paths` goes when copied into `folder` (`from`, `to`): its
/// own name there, or [`copy_path`]'s when that is taken (so a paste into
/// the item's own folder makes `name copy`); or why it can't be copied: a
/// folder into itself or one of its own folders. `exists` says which paths
/// are taken.
pub(crate) fn copy_plan(paths: &[PathBuf], folder: &Path, exists: impl Fn(&Path) -> bool) -> Vec<(PathBuf, Result<PathBuf, String>)> {
    let mut taken: Vec<PathBuf> = Vec::new();
    paths
        .iter()
        .filter(|path| !inside_another(path, paths.iter().map(PathBuf::as_path)))
        .filter_map(|path| {
            let name = path.file_name()?;
            if folder.starts_with(path) {
                return Some((path.clone(), Err(format!("{} can't go into itself.", name.to_string_lossy()))));
            }
            let to = folder.join(name);
            let free = |candidate: &Path| !exists(candidate) && !taken.iter().any(|taken| taken == candidate);
            let to = if free(&to) { to } else { copy_path(&to, path.is_dir(), |candidate| !free(candidate)) };
            taken.push(to.clone());
            Some((path.clone(), Ok(to)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// A fresh folder of its own under the temp folder.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-explorer-ops-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn new_items_go_into_the_folder_clicked_or_the_files_folder() {
        let root = Path::new(r"C:\work\app");
        let src = root.join("src");
        let main = src.join("main.rs");
        assert_eq!(target_folder(Some((&src, true)), root), src);
        assert_eq!(target_folder(Some((&main, false)), root), src);
        assert_eq!(target_folder(Some((&root.join("Cargo.toml"), false)), root), root);
        assert_eq!(target_folder(None, root), root);
        // A file outside the folder (a filter result can't be, but still).
        assert_eq!(target_folder(Some((Path::new(r"D:\other\x.rs"), false)), root), root);
    }

    #[test]
    fn a_move_skips_what_is_there_and_refuses_clashes_and_loops() {
        let root = Path::new(r"C:\work\app");
        let (src, tests) = (root.join("src"), root.join("tests"));
        let (a, b) = (src.join("a.rs"), tests.join("b.rs"));
        let none = |_: &Path| false;
        assert_eq!(move_plan(&[a.clone(), b.clone()], &tests, none), Ok(vec![(a.clone(), tests.join("a.rs"))]));
        assert!(move_plan(std::slice::from_ref(&src), &src.join("deep"), none).unwrap_err().contains("itself"));
        let taken = tests.join("a.rs");
        assert!(move_plan(std::slice::from_ref(&a), &tests, |path| path == taken).unwrap_err().contains("already has a.rs"));
        let other = root.join("x").join("a.rs");
        assert!(move_plan(&[a, other], &tests, none).is_err());
    }

    #[test]
    fn a_paste_takes_a_copy_name_when_the_name_is_taken_and_never_goes_into_itself() {
        let root = Path::new(r"C:\work\app");
        let (src, docs) = (root.join("src"), root.join("docs"));
        let (main, notes) = (src.join("main.rs"), docs.join("main.rs"));
        let on_disk = [main.clone(), notes.clone(), src.clone(), docs.clone()];
        let exists = |path: &Path| on_disk.iter().any(|known| known == path);
        // Into its own folder: a copy beside it.
        assert_eq!(copy_plan(std::slice::from_ref(&main), &src, exists), vec![(main.clone(), Ok(src.join("main copy.rs")))]);
        // Two items of the same name: the second takes the next free name.
        let both = copy_plan(&[main.clone(), notes.clone()], &root.join("out"), exists);
        assert_eq!(both[0].1, Ok(root.join("out").join("main.rs")));
        assert_eq!(both[1].1, Ok(root.join("out").join("main copy.rs")));
        // A folder into itself or below itself would copy forever.
        let looped = copy_plan(std::slice::from_ref(&src), &src.join("deep"), exists);
        assert_eq!(looped, vec![(src.clone(), Err("src can't go into itself.".into()))]);
        assert!(copy_plan(std::slice::from_ref(&src), &src, exists)[0].1.is_err());
        // A sibling with a longer name is no loop.
        assert_eq!(copy_plan(std::slice::from_ref(&src), &root.join("srcs"), exists)[0].1, Ok(root.join("srcs").join("src")));
    }

    #[test]
    fn names_are_checked_before_anything_is_made() {
        let dir = scratch("names");
        fs::write(dir.join("taken.rs"), "").unwrap();
        fs::create_dir(dir.join("src")).unwrap();
        assert_eq!(resolve_name("  new.rs ", &dir, None), Ok(dir.join("new.rs")));
        assert_eq!(resolve_name("", &dir, None), Err("Type a name".into()));
        assert_eq!(resolve_name("   ", &dir, None), Err("Type a name".into()));
        assert_eq!(resolve_name("taken.rs", &dir, None), Err("“taken.rs” already exists here".into()));
        assert_eq!(resolve_name("src", &dir, None), Err("“src” already exists here".into()));
        assert_eq!(resolve_name("..", &dir, None), Err("“..” can't be a name".into()));
        assert_eq!(resolve_name("a//b", &dir, None), Err("Each part of the path needs a name".into()));
        assert_eq!(resolve_name("/a", &dir, None), Err("Each part of the path needs a name".into()));
        assert_eq!(resolve_name("taken.rs/x", &dir, None), Err("“taken.rs” is a file, not a folder".into()));
        assert_eq!(resolve_name(&"x".repeat(256), &dir, None), Err("A name can be 255 characters at most".into()));
        assert!(resolve_name("tab\there", &dir, None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn names_windows_cannot_hold_are_refused() {
        let dir = scratch("windows-names");
        assert_eq!(resolve_name("a:b", &dir, None), Err("A name can't contain :".into()));
        assert_eq!(resolve_name("what?", &dir, None), Err("A name can't contain ?".into()));
        assert_eq!(resolve_name("notes.", &dir, None), Err("A name can't end with a dot or a space".into()));
        assert_eq!(resolve_name("con", &dir, None), Err("“CON” is reserved by Windows".into()));
        assert_eq!(resolve_name("nul.txt", &dir, None), Err("“NUL” is reserved by Windows".into()));
        assert_eq!(resolve_name("src/com1.rs", &dir, None), Err("“COM1” is reserved by Windows".into()));
        // Only the device names themselves.
        assert_eq!(resolve_name("console.rs", &dir, None), Ok(dir.join("console.rs")));
        assert_eq!(resolve_name("com0", &dir, None), Ok(dir.join("com0")));
        assert_eq!(resolve_name("com10", &dir, None), Ok(dir.join("com10")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_paths_name_every_folder_on_the_way() {
        let dir = scratch("nested");
        let target = resolve_name(r"src/a\b.rs", &dir, None).unwrap();
        assert_eq!(target, dir.join("src").join("a").join("b.rs"));
        create(&target, false).unwrap();
        assert!(dir.join("src").join("a").is_dir());
        assert!(target.is_file());
        // Again: it exists now.
        assert_eq!(resolve_name("src/a/b.rs", &dir, None), Err("“src/a/b.rs” already exists here".into()));
        assert!(create(&target, false).is_err(), "create never overwrites");
        let folder = resolve_name("src/a/deeper/still", &dir, None).unwrap();
        create(&folder, true).unwrap();
        assert!(folder.is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rename_takes_one_name_and_its_own_is_no_clash() {
        let dir = scratch("rename");
        let file = dir.join("main.rs");
        fs::write(&file, "").unwrap();
        fs::write(dir.join("lib.rs"), "").unwrap();
        assert_eq!(resolve_name("app.rs", &dir, Some(&file)), Ok(dir.join("app.rs")));
        assert_eq!(resolve_name("main.rs", &dir, Some(&file)), Ok(file.clone()), "unchanged");
        assert_eq!(resolve_name("lib.rs", &dir, Some(&file)), Err("“lib.rs” already exists here".into()));
        assert_eq!(resolve_name("src/main.rs", &dir, Some(&file)), Err("A name can't contain / or \\".into()));
        assert_eq!(resolve_name("Main.rs", &dir, Some(&file)), Ok(dir.join("Main.rs")), "a case-only rename");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn copies_get_the_first_free_copy_name() {
        let taken = [PathBuf::from("/p/main copy.rs"), PathBuf::from("/p/main copy 2.rs")];
        let exists = |path: &Path| taken.iter().any(|taken| taken == path);
        assert_eq!(copy_path(Path::new("/p/main.rs"), false, exists), PathBuf::from("/p/main copy 3.rs"));
        assert_eq!(copy_path(Path::new("/p/lib.rs"), false, exists), PathBuf::from("/p/lib copy.rs"));
        assert_eq!(copy_path(Path::new("/p/.gitignore"), false, exists), PathBuf::from("/p/.gitignore copy"));
        assert_eq!(copy_path(Path::new("/p/Makefile"), false, exists), PathBuf::from("/p/Makefile copy"));
        assert_eq!(copy_path(Path::new("/p/v1.2"), true, exists), PathBuf::from("/p/v1.2 copy"));
    }

    #[test]
    fn a_folder_is_copied_with_everything_in_it() {
        let dir = scratch("copy");
        let from = dir.join("src");
        fs::create_dir_all(from.join("deep")).unwrap();
        fs::write(from.join("a.rs"), "fn a() {}").unwrap();
        fs::write(from.join("deep").join("b.rs"), "fn b() {}").unwrap();
        let to = copy_path(&from, true, Path::exists);
        copy_recursive(&from, &to).unwrap();
        assert_eq!(to, dir.join("src copy"));
        assert_eq!(fs::read_to_string(to.join("a.rs")).unwrap(), "fn a() {}");
        assert_eq!(fs::read_to_string(to.join("deep").join("b.rs")).unwrap(), "fn b() {}");
        assert!(copy_recursive(&from.join("a.rs"), &to.join("a.rs")).is_err(), "never over a file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_files_follow_a_rename() {
        let from = Path::new("/app/src");
        let to = Path::new("/app/source");
        assert_eq!(moved(Path::new("/app/src"), from, to), Some(to.to_path_buf()));
        assert_eq!(moved(Path::new("/app/src/a/b.rs"), from, to), Some(to.join("a").join("b.rs")));
        assert_eq!(moved(Path::new("/app/srcs/b.rs"), from, to), None, "a sibling with a longer name");
        assert_eq!(moved(Path::new("/app/main.rs"), from, to), None);
    }

    #[test]
    fn a_rename_selects_the_name_up_to_its_extension() {
        assert_eq!(stem_len("main.rs", false), 4);
        assert_eq!(stem_len("archive.tar.gz", false), 11);
        assert_eq!(stem_len(".gitignore", false), 10);
        assert_eq!(stem_len("Makefile", false), 8);
        assert_eq!(stem_len("v1.2", true), 4);
    }

    #[test]
    fn a_folder_selected_with_its_own_files_goes_alone() {
        let folder = PathBuf::from("/p/src");
        let paths = vec![folder.clone(), folder.join("main.rs"), folder.join("sub/lib.rs"), PathBuf::from("/p/README.md")];
        let to = Path::new("/q");
        let moved: Vec<PathBuf> = move_plan(&paths, to, |_| false).unwrap().into_iter().map(|(from, _)| from).collect();
        assert_eq!(moved, [folder.clone(), PathBuf::from("/p/README.md")]);
        let copied: Vec<PathBuf> = copy_plan(&paths, to, |_| false).into_iter().map(|(from, _)| from).collect();
        assert_eq!(copied, moved);
        assert!(!inside_another(Path::new("/p/srcs"), [folder.as_path()]));
    }
}
