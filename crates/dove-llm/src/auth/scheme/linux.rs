use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind},
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
};

use anyhow::Context as _;

// Only advertise schemes we can receive via the installed dove.desktop.
const SCHEME: &str = "zcode";
const MAX_URL_BYTES: usize = 8192;

fn supported(scheme: &str) -> bool {
    scheme.eq_ignore_ascii_case(SCHEME)
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute())
}

fn socket_path(dir: &Path) -> PathBuf {
    dir.join("dove-zcode-oauth.sock")
}

pub(super) struct Receiver {
    socket: UnixDatagram,
    path: PathBuf,
    _lock: File,
}

impl Receiver {
    pub(super) fn start(scheme: &str) -> anyhow::Result<Option<Self>> {
        Ok(match runtime_dir().filter(|_| supported(scheme)) {
            Some(dir) => Some(Self::bind(&dir)?),
            None => None,
        })
    }

    fn bind(dir: &Path) -> anyhow::Result<Self> {
        // XDG_RUNTIME_DIR belongs to this user. The kernel releases the lock
        // after a crash, so only the next lock holder can remove a stale socket.
        let lock = OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("dove-zcode-oauth.lock"))?;
        lock.try_lock().context("another dove login may already be waiting for Z.AI")?;
        let path = socket_path(dir);
        match fs::remove_file(&path) {
            Ok(()) => (),
            Err(err) if err.kind() == ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
        let socket = UnixDatagram::bind(&path)?;
        let receiver = Self { socket, path, _lock: lock };
        receiver.socket.set_nonblocking(true)?;
        Ok(receiver)
    }

    pub(super) fn take(&self) -> Option<String> {
        let mut bytes = [0; MAX_URL_BYTES + 1];
        let len = self.socket.recv(&mut bytes).ok()?;
        (len <= MAX_URL_BYTES).then(|| std::str::from_utf8(&bytes[..len]).ok().map(str::to_owned)).flatten()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A desktop launch with a zcode URL relays it and exits; a menu launch has no URL.
pub(super) fn is_callback(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| supported(scheme))
}

pub(super) fn relay(url: &str) -> anyhow::Result<()> {
    let dir = runtime_dir().context("XDG_RUNTIME_DIR is not set")?;
    send(&dir, url)?;
    Ok(())
}

fn send(dir: &Path, url: &str) -> io::Result<()> {
    if url.len() > MAX_URL_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidInput, "OAuth callback URL is too long"));
    }
    let socket = UnixDatagram::unbound()?;
    socket.set_nonblocking(true)?;
    socket.send_to(url.as_bytes(), socket_path(dir))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_callback_round_trip_and_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let url = "ZCODE://zai-auth/callback?code=a%2Bb&state=123";
        assert!(is_callback(url));
        assert!(!is_callback("https://zai-auth/callback"));
        assert!(!is_callback("zcode.txt"));
        assert!(send(dir, url).is_err());

        // Simulate a crash leaving a socket pathname but no lock holder.
        drop(UnixDatagram::bind(socket_path(dir)).unwrap());
        let receiver = Receiver::bind(dir).unwrap();
        assert_eq!(receiver.take(), None);
        assert!(Receiver::bind(dir).is_err());
        assert_eq!(send(dir, &"x".repeat(MAX_URL_BYTES + 1)).unwrap_err().kind(), ErrorKind::InvalidInput);
        send(dir, url).unwrap();
        assert_eq!(receiver.take().as_deref(), Some(url));
        drop(receiver);
        assert!(!socket_path(dir).exists());
        assert!(send(dir, url).is_err());
        assert!(Receiver::bind(dir).is_ok());
    }
}
