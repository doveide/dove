//! A desktop entry per scheme, the default handler through `xdg-mime` where
//! no other app has the scheme, and a datagram socket the launched copy
//! forwards the URL over. When the login ends, the entry goes, and so does
//! the default dove took.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind},
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use super::{Context as _, scheme_of, without_handler};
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
    /// The scheme's desktop entry, undone on drop.
    registered: Option<Registered>,
}

impl Receiver {
    pub fn start(scheme: &str) -> Result<Option<Self>> {
        let Some(dir) = runtime_dir() else { return Ok(None) };
        let mut receiver = Self::bind(&dir)?;
        // Without the entry an installed dove.desktop may still route the
        // URL here; the paste prompt stays either way.
        match register(scheme) {
            Ok(registered) => receiver.registered = Some(registered),
            Err(err) => log::info!("URL callback: {scheme}:// not registered with the desktop: {err}"),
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
        let receiver = Self { socket, path, _lock: lock, registered: None };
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
        if let Some(registered) = &self.registered {
            registered.undo();
        }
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

/// Dove's desktop entry for a scheme, while a login waits.
struct Registered {
    entry: PathBuf,
    /// `x-scheme-handler/<scheme>`.
    mime: String,
    /// The entry's id, `dove-url-<scheme>.desktop`.
    id: String,
    /// The `mimeapps.list` files that may name it the default: none when
    /// another app's default was left alone.
    lists: Vec<PathBuf>,
}

impl Registered {
    /// Give the scheme back: dove's entry out of the `mimeapps.list` files
    /// where it is the default, and the entry itself deleted.
    fn undo(&self) {
        for list in &self.lists {
            let Ok(text) = fs::read_to_string(list) else { continue };
            if let Some(text) = without_handler(&text, &self.mime, &self.id)
                && let Err(err) = fs::write(list, text)
            {
                log::info!("URL callback: giving {} back in {}: {err}", self.mime, list.display());
            }
        }
        let _ = fs::remove_file(&self.entry);
    }
}

/// Write dove's desktop entry for `scheme` (this dove, or the AppImage it
/// runs from) and make it the scheme's handler unless another app already
/// is: the user's choice stays. What was done, to undo when the login ends.
fn register(scheme: &str) -> Result<Registered> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| dove_home::home_dir().map(|home| home.join(".local").join("share")))
        .context(|| "no home folder".into())?;
    let apps = data.join("applications");
    fs::create_dir_all(&apps).context(|| format!("creating {}", apps.display()))?;
    let scheme = scheme.to_ascii_lowercase();
    let id = format!("dove-url-{scheme}.desktop");
    let exe = match crate::process::appimage() {
        Some(image) => image.to_path_buf(),
        None => std::env::current_exe().context(|| "locating dove's executable".into())?,
    };
    let exe = exe.to_str().context(|| "dove's path is not UTF-8".into())?;
    let entry = desktop_entry(exe, &scheme);
    let path = apps.join(&id);
    if fs::read_to_string(&path).ok().as_deref() != Some(entry.as_str()) {
        fs::write(&path, entry).context(|| format!("writing {}", path.display()))?;
    }
    let mut registered = Registered { entry: path, mime: format!("x-scheme-handler/{scheme}"), id, lists: Vec::new() };
    let ours = match xdg_mime(&["query", "default", &registered.mime]) {
        // A dove that ended without giving it back left it.
        Ok(current) if current == registered.id => true,
        Ok(current) if current.is_empty() => xdg_mime(&["default", &registered.id, &registered.mime])
            .inspect_err(|err| log::info!("URL callback: {scheme}:// links don't come to dove: {err}"))
            .is_ok(),
        Ok(current) => {
            log::info!("URL callback: {scheme}:// links open {current}; dove takes the pasted redirect instead");
            false
        }
        Err(err) => {
            log::info!("URL callback: {scheme}:// links don't come to dove: {err}");
            false
        }
    };
    if ours {
        // Where `xdg-mime default` writes: the config folder, and on older
        // desktops among the applications.
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| dove_home::home_dir().map(|home| home.join(".config")));
        registered.lists = config.into_iter().map(|config| config.join("mimeapps.list")).chain([apps.join("mimeapps.list")]).collect();
    }
    Ok(registered)
}

/// How long `xdg-mime` may take: the login waits for it before the browser
/// opens.
const XDG_MIME_TIMEOUT: Duration = Duration::from_secs(5);

fn xdg_mime(args: &[&str]) -> Result<String> {
    let mut child = Command::new("xdg-mime")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(|| "running xdg-mime".into())?;
    let started = Instant::now();
    while child.try_wait()?.is_none() {
        if started.elapsed() > XDG_MIME_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Os(format!("xdg-mime {} took over {}s", args.join(" "), XDG_MIME_TIMEOUT.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output()?;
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
