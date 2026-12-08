//! A desktop entry per scheme, the default handler through `xdg-mime` where
//! no other app has the scheme, and a datagram socket the launched copy
//! forwards the URL over.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind},
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    process::Command,
};

use super::{Context as _, scheme_of};
use crate::{Error, Result};

/// What dove's own desktop entry passes the URL with: `--oauth-url <url>`.
const URL_ARG: &str = "--oauth-url";
/// The scheme the installed `dove.desktop` advertises (`Exec=dove %u`): a
/// bare URL argument of it is a callback too.
const INSTALLED_SCHEME: &str = "zcode";
const MAX_URL_BYTES: usize = 8192;

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute())
}

fn socket_path(dir: &Path) -> PathBuf {
    dir.join("dove-url-callback.sock")
}

pub fn relay_if_asked(arg: &OsStr, mut rest: impl Iterator<Item = OsString>) -> bool {
    let url = if arg == URL_ARG {
        rest.next()
    } else {
        Some(arg.to_owned()).filter(|arg| {
            arg.to_str()
                .and_then(scheme_of)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case(INSTALLED_SCHEME))
        })
    };
    let Some(url) = url else { return false };
    let sent = url
        .into_string()
        .map_err(|_| Error::Os("the callback URL is not UTF-8".into()))
        .and_then(|url| relay(&url));
    if let Err(err) = sent {
        log::warn!("URL callback relay: {err}");
    }
    true
}

/// URLs come through the relay, not as events.
pub fn deliver(_url: &str) -> bool {
    false
}

pub struct Receiver {
    socket: UnixDatagram,
    path: PathBuf,
    _lock: File,
}

impl Receiver {
    pub fn start(scheme: &str) -> Result<Option<Self>> {
        let Some(dir) = runtime_dir() else { return Ok(None) };
        let receiver = Self::bind(&dir)?;
        // Without the entry an installed dove.desktop may still route the
        // URL here; the paste prompt stays either way.
        if let Err(err) = register(scheme) {
            log::info!("URL callback: {scheme}:// not registered with the desktop: {err}");
        }
        Ok(Some(receiver))
    }

    fn bind(dir: &Path) -> Result<Self> {
        // XDG_RUNTIME_DIR belongs to this user. The kernel releases the lock
        // after a crash, so only the next lock holder can remove a stale socket.
        let lock = OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("dove-url-callback.lock"))?;
        lock.try_lock().context(|| "another dove login may already be waiting for its callback".into())?;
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

    pub fn take(&self) -> Option<String> {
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

fn relay(url: &str) -> Result<()> {
    let dir = runtime_dir().context(|| "XDG_RUNTIME_DIR is not set".into())?;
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

/// Write dove's desktop entry for `scheme` (this executable) and make it the
/// scheme's handler unless another app already is: the user's choice stays.
fn register(scheme: &str) -> Result<()> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| dove_home::home_dir().map(|home| home.join(".local").join("share")))
        .context(|| "no home folder".into())?;
    let apps = data.join("applications");
    fs::create_dir_all(&apps).context(|| format!("creating {}", apps.display()))?;
    let scheme = scheme.to_ascii_lowercase();
    let id = format!("dove-url-{scheme}.desktop");
    let exe = std::env::current_exe().context(|| "locating dove's executable".into())?;
    let exe = exe.to_str().context(|| "dove's path is not UTF-8".into())?;
    let entry = desktop_entry(exe, &scheme);
    let path = apps.join(&id);
    if fs::read_to_string(&path).ok().as_deref() != Some(entry.as_str()) {
        fs::write(&path, entry).context(|| format!("writing {}", path.display()))?;
    }
    let mime = format!("x-scheme-handler/{scheme}");
    let current = xdg_mime(&["query", "default", &mime])?;
    if current.is_empty() {
        xdg_mime(&["default", &id, &mime])?;
    } else if current != id {
        log::info!("URL callback: {scheme}:// links open {current}; dove takes the pasted redirect instead");
    }
    Ok(())
}

fn xdg_mime(args: &[&str]) -> Result<String> {
    let output = Command::new("xdg-mime").args(args).output().context(|| "running xdg-mime".into())?;
    if !output.status.success() {
        return Err(Error::Os(format!("xdg-mime {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A hidden entry that runs `exe --oauth-url <url>` for `scheme` links.
fn desktop_entry(exe: &str, scheme: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=dove\nNoDisplay=true\nTerminal=false\nExec={} {URL_ARG} %u\nMimeType=x-scheme-handler/{scheme};\n",
        exec_argument(exe)
    )
}

/// `value` as one argument of an `Exec` key: quoted, with `"`, `` ` ``, `$`
/// and `\` escaped for the quoting and again for the key's string, and `%`
/// doubled (the Desktop Entry spec's rules).
fn exec_argument(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(c);
            },
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::scheme::tests::temp_dir;

    #[test]
    fn desktop_callback_round_trip_and_cleanup() {
        let tmp = temp_dir("linux");
        let dir = tmp.as_path();
        let url = "ZCODE://zai-auth/callback?code=a%2Bb&state=123";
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
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_entry_runs_this_dove_with_the_url() {
        assert_eq!(exec_argument("/opt/dove/bin/dove"), "\"/opt/dove/bin/dove\"");
        assert_eq!(exec_argument("/home/a b/$x/100%/q\"\\"), "\"/home/a b/\\\\$x/100%%/q\\\\\"\\\\\\\\\"");
        let entry = desktop_entry("/opt/dove", "zcode");
        assert!(entry.contains("Exec=\"/opt/dove\" --oauth-url %u\n"), "{entry}");
        assert!(entry.contains("MimeType=x-scheme-handler/zcode;\n"));
        assert!(entry.contains("NoDisplay=true"));
    }
}
