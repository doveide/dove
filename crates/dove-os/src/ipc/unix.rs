//! Unix sockets in the user's runtime directory.

use std::{
    io,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};

pub type Stream = UnixStream;

pub const SUFFIX: &str = ".sock";
/// A socket file outlives its process: listings check each one answers.
pub const LISTING_IS_LIVE: bool = false;

/// `XDG_RUNTIME_DIR` (private to the user) when set, else the temporary
/// folder (per user on macOS).
pub fn dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
}

pub fn file_name(name: &str) -> String {
    format!("{name}{SUFFIX}")
}

/// A socket connects at once or not at all: `wait` is for pipes.
pub fn connect(path: &Path, _wait: Duration) -> io::Result<Stream> {
    UnixStream::connect(path)
}

pub fn drain(_stream: &Stream) -> io::Result<()> {
    Ok(())
}

#[derive(Debug)]
pub struct Listener {
    listener: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        if UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("another process serves {}", path.display()),
            ));
        }
        // A socket left by a process that ended: nobody answers on it.
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {},
        }
        Ok(Self { listener: UnixListener::bind(path)?, path: path.to_owned() })
    }

    pub fn accept(&mut self) -> io::Result<Stream> {
        self.listener.accept().map(|(stream, _)| stream)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The user's login name.
pub fn user() -> String {
    std::env::var("USER").unwrap_or_default()
}
