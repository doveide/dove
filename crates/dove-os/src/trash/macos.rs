use std::path::Path;

use objc2_foundation::{NSFileManager, NSURL};

use super::Otherwise;
use crate::{Error, Result};

/// `NSFileManager trashItemAtURL`: the Finder's Trash, with Put Back.
pub(super) fn trash(path: &Path, _: Otherwise) -> Result<()> {
    // The file manager's objects are released when the pool ends: callers
    // run this on background threads, which have none of their own.
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::from_file_path(path).ok_or(Error::Unsupported("a path macOS can name"))?;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|err| Error::Os(err.localizedDescription().to_string()))
    })
}
