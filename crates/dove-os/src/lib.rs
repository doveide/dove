//! Every operating-system primitive dove uses: one API, with a Windows, a
//! macOS and a Linux implementation of each. dove's features call this crate
//! instead of the OS; a feature an OS can't support asks `supported()` (or
//! gets [`Error::Unsupported`]) and hides or explains itself.
//!
//! Each module keeps its shared API in `<module>.rs` and one file per OS in
//! `<module>/{windows,macos,linux}.rs`.

use std::{ffi::OsStr, fmt};

pub mod badge;
pub mod cli;
pub mod desktop;
pub mod dialog;
#[cfg(all(unix, any(target_os = "linux", test)))]
mod icon_file;
pub mod ipc;
pub mod notify;
pub mod open;
pub mod paths;
pub mod privacy;
pub mod process;
pub mod secrets;
pub mod shells;
pub mod sound;
pub mod spawn;
pub mod trash;
pub mod tray;
pub mod window;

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

/// Whether dove runs in a Wayland session, by any sign of one. Every module
/// asks this one question, so the session is Wayland to all of them or to
/// none: with an X display beside Wayland's, that display is XWayland, which
/// lists, shows and takes input for X apps only.
#[cfg(target_os = "linux")]
fn wayland() -> bool {
    wayland_session(std::env::var_os("WAYLAND_DISPLAY").as_deref(), std::env::var_os("XDG_SESSION_TYPE").as_deref())
}

/// A Wayland display to connect to (GPUI then opens Wayland windows), or a
/// session that says it is Wayland: `wayland` over these variables.
// Only Linux has Wayland sessions; the tests run on every OS.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn wayland_session(wayland_display: Option<&OsStr>, session_type: Option<&OsStr>) -> bool {
    wayland_display.is_some_and(|display| !display.is_empty()) || session_type.is_some_and(|kind| kind.eq_ignore_ascii_case("wayland"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_sign_of_wayland_makes_a_wayland_session() {
        let os = |value: &'static str| Some(OsStr::new(value));
        // Both displays set, the session type unsaid or not Wayland (a
        // compositor started from a TTY, ssh, tmux): Wayland all the same.
        assert!(wayland_session(os("wayland-0"), None));
        assert!(wayland_session(os("wayland-0"), os("tty")));
        assert!(wayland_session(None, os("Wayland")));
        assert!(!wayland_session(None, os("x11")));
        assert!(!wayland_session(os(""), None), "an empty display is none");
        assert!(!wayland_session(None, None));
    }
}
