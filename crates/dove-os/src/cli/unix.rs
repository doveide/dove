use std::{
    io,
    path::{Path, PathBuf},
};

use crate::{Error, Result};

/// `link` names another program's file, not a link: leave it alone.
pub(super) fn refuse_other(link: &Path) -> Result<()> {
    if link.symlink_metadata().is_ok_and(|meta| !meta.file_type().is_symlink()) {
        return Err(Error::Os(format!("{} is another program's; remove it, then try again", link.display())));
    }
    Ok(())
}

/// Link `link` to `target`, making its folder and replacing an earlier
/// link.
pub(super) fn link(target: &Path, link: &Path) -> io::Result<()> {
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::remove_file(link) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    std::os::unix::fs::symlink(target, link)
}

/// Whether `dir` is on this process's PATH.
pub(super) fn on_path(dir: &Path) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|entry| crate::paths::same_path(&entry, dir)))
}

/// This program, links resolved: a cask or package may run it through one.
pub(super) fn this_program() -> io::Result<PathBuf> {
    std::env::current_exe()?.canonicalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_replaces_a_link_and_never_a_file() {
        let root = std::env::temp_dir().join(format!("dove-os-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (first, second) = (root.join("first"), root.join("second"));
        std::fs::write(&first, "").unwrap();
        std::fs::write(&second, "").unwrap();
        let at = root.join("bin").join("dove");
        refuse_other(&at).unwrap();
        link(&first, &at).unwrap();
        refuse_other(&at).unwrap();
        link(&second, &at).unwrap();
        assert_eq!(std::fs::read_link(&at).unwrap(), second);
        assert!(refuse_other(&first).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
