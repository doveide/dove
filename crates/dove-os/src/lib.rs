//! Every operating-system primitive dove uses: one API, with a Windows, a
//! macOS and a Linux implementation of each. dove's features call this crate
//! instead of the OS; a feature an OS can't support asks `supported()` (or
//! gets [`Error::Unsupported`]) and hides or explains itself.
//!
//! Each module keeps its shared API in `<module>.rs` and one file per OS in
//! `<module>/{windows,macos,linux}.rs`.

use std::fmt;

pub mod spawn;
pub mod cli;
pub mod process;
pub mod paths;
pub mod shells;
pub mod trash;
pub mod open;
pub mod secrets;
pub mod notify;
pub mod tray;
pub mod badge;
pub mod sound;
pub mod ipc;
pub mod window;
pub mod desktop;

/// Why an OS primitive didn't happen.
#[derive(Debug)]
pub enum Error {
    /// This OS (or this session of it: Wayland, no app bundle, no D-Bus) can't
    /// do it; the text says what's missing.
    Unsupported(&'static str),
    Io(std::io::Error),
    /// The OS said no, in its words.
    Os(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported(what) => write!(f, "not supported here: {what}"),
            Error::Io(error) => error.fmt(f),
            Error::Os(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error::Io(error)
    }
}
