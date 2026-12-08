use std::path::Path;

use super::Otherwise;
use crate::{Error, Result};

/// The freedesktop.org Trash: the home trash for items on the home's file
/// system, the volume's `.Trash/$uid` or `.Trash-$uid` for others, with the
/// `.trashinfo` file managers read to restore an item.
pub(super) fn trash(path: &Path, _: Otherwise) -> Result<()> {
    ::trash::delete(path).map_err(|err| Error::Os(err.to_string()))
}
