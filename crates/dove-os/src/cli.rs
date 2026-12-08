//! This program as a command in terminals (`dove .`, as `code .` and
//! `zed .` work): putting it where a shell finds it.

use std::path::PathBuf;

use crate::Result;

#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(all(unix, not(target_os = "macos")))]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(windows)]
use windows as imp;

/// Where [`install`] put the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// The link made (macOS, Linux), or the folder put on the PATH
    /// (Windows).
    pub at: PathBuf,
    /// Whether a new terminal finds it: the link's folder is on the PATH,
    /// or (Windows) the folder is on the user's PATH now. When not, the user
    /// has to add the folder (most Linux systems do at the next login once
    /// `~/.local/bin` exists).
    pub on_path: bool,
}

/// Make this program the command `name` in new terminals:
/// - **macOS:** a link `/usr/local/bin/<name>`, on the PATH macOS sets up
///   (`/etc/paths`), as VS Code and Zed do. macOS asks for an administrator's
///   password when `/usr/local/bin` isn't the user's to write; `Ok(None)`
///   when that prompt was cancelled.
/// - **Linux:** a link `~/.local/bin/<name>` (where a user's own programs
///   go), to the AppImage when this program runs from one.
/// - **Windows:** the program's folder on the user's PATH, and running
///   programs told the environment changed; the command is the program's
///   file name. Nothing changes when the PATH has it already (the
///   installer's PATH task).
///
/// A link replaces an earlier link, never a file of another program.
pub fn install(name: &str) -> Result<Option<Installed>> {
    imp::install(name)
}
