use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use super::{Installed, unix};
use crate::{Error, Result};

pub(super) fn install(name: &str) -> Result<Option<Installed>> {
    let home = crate::paths::home_dir().ok_or(Error::Unsupported("no home folder to put the command in"))?;
    install_in(&home, std::env::var_os("APPIMAGE"), name).map(Some)
}

/// [`install`] into `home`, with `appimage` as `$APPIMAGE`.
fn install_in(home: &Path, appimage: Option<OsString>, name: &str) -> Result<Installed> {
    // An AppImage runs from a mount that changes every start: link the
    // image itself.
    let target = match appimage.map(PathBuf::from).filter(|path| path.is_file()) {
        Some(image) => image,
        None => unix::this_program()?,
    };
    let dir = home.join(".local").join("bin");
    let link = dir.join(name);
    unix::refuse_other(&link)?;
    unix::link(&target, &link)?;
    Ok(Installed { on_path: unix::on_path(&dir), at: link })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `~/.local/bin/<name>` links to the AppImage when there is one, to
    /// this program otherwise, and never replaces another program's file.
    #[test]
    fn the_command_links_the_appimage_or_this_program_from_local_bin() {
        let home = std::env::temp_dir().join(format!("dove-os-cli-linux-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let image = home.join("dove.AppImage");
        std::fs::write(&image, "").unwrap();
        let link = home.join(".local").join("bin").join("dove");

        let installed = install_in(&home, Some(image.clone().into()), "dove").unwrap();
        assert_eq!(installed.at, link);
        assert_eq!(std::fs::read_link(&link).unwrap(), image);
        // An `$APPIMAGE` that names no file: this program.
        install_in(&home, Some(home.join("gone.AppImage").into()), "dove").unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), std::env::current_exe().unwrap().canonicalize().unwrap());

        let other = home.join(".local").join("bin").join("other");
        std::fs::write(&other, "").unwrap();
        assert!(install_in(&home, None, "other").is_err());
        assert!(!other.symlink_metadata().unwrap().file_type().is_symlink());
        std::fs::remove_dir_all(&home).unwrap();
    }
}
