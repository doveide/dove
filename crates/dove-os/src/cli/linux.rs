use std::path::PathBuf;

use super::{Installed, unix};
use crate::{Error, Result};

pub(super) fn install(name: &str) -> Result<Option<Installed>> {
    // An AppImage runs from a mount that changes every start: link the
    // image itself.
    let target = match std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|path| path.is_file()) {
        Some(image) => image,
        None => unix::this_program()?,
    };
    let dir = crate::paths::home_dir().ok_or(Error::Unsupported("no home folder to put the command in"))?.join(".local").join("bin");
    let link = dir.join(name);
    unix::refuse_other(&link)?;
    unix::link(&target, &link)?;
    Ok(Some(Installed { on_path: unix::on_path(&dir), at: link }))
}
