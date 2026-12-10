use std::path::PathBuf;

use super::{Handle, OpenOptions};
use crate::{Error, Result};

pub fn supported() -> bool {
    false
}

pub fn open_paths(_owner: Option<Handle>, _options: OpenOptions, done: Box<dyn FnOnce(Result<Option<Vec<PathBuf>>>) + Send>) {
    done(Err(Error::Unsupported("native open dialog with a starting folder")));
}
