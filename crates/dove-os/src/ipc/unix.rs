//! Unix sockets in the user's runtime directory.

use std::{
    io,
    os::{
        fd::AsRawFd as _,
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub type Stream = UnixStream;

pub const SUFFIX: &str = ".sock";
/// A socket file outlives its process: listings check each one answers.
pub const LISTING_IS_LIVE: bool = false;

/// A folder only the user can open: `XDG_RUNTIME_DIR` or the temporary
/// folder (per user on macOS), else a `dove-<uid>` folder in it
/// ([`crate::paths::runtime_dir`]).
pub fn dir() -> PathBuf {
    crate::paths::runtime_dir()
}

pub fn file_name(name: &str) -> String {
    format!("{name}{SUFFIX}")
}

/// A socket connects at once or not at all: `wait` is for pipes. Only a
/// server running as this user is talked to.
pub fn connect(path: &Path, _wait: Duration) -> io::Result<Stream> {
    let stream = UnixStream::connect(path)?;
    // SAFETY: `geteuid` only reads the process's credentials.
    let ours = unsafe { libc::geteuid() };
    if !super::same_user(peer_uid(&stream).ok(), Some(ours)) {
        return Err(super::served_by_another_user(path));
    }
    Ok(stream)
}

/// The user the process at the other end of `stream` runs as.
#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` outlive the call, and `len` is `cred`'s size.
    let read = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &raw mut len) };
    if read == 0 { Ok(cred.uid) } else { Err(io::Error::last_os_error()) }
}

/// The user the process at the other end of `stream` runs as.
#[cfg(not(target_os = "linux"))]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: `uid` and `gid` outlive the call.
    let read = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) };
    if read == 0 { Ok(uid) } else { Err(io::Error::last_os_error()) }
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
        if let Some(dir) = path.parent() {
            crate::paths::private_dir(dir)?;
        }
        if UnixStream::connect(path).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, format!("another process serves {}", path.display())));
        }
        // A socket left by a process that ended: nobody answers on it.
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        Ok(Self { listener: UnixListener::bind(path)?, path: path.to_owned() })
    }

    pub fn accept(&mut self) -> io::Result<Stream> {
        // SAFETY: `geteuid` only reads the process's credentials.
        let ours = unsafe { libc::geteuid() };
        loop {
            let (stream, _) = self.listener.accept()?;
            if super::same_user(peer_uid(&stream).ok(), Some(ours)) {
                return Ok(stream);
            }
            log::warn!("socket {}: rejected client running as another user", self.path.display());
        }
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
