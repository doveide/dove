//! A URL scheme (`zcode://`) handled by dove while a login waits for its
//! redirect.
//!
//! - Windows: dove registers itself under `HKCU\Software\Classes\<scheme>`
//!   for as long as the [`Receiver`] lives. The browser launches
//!   `dove.exe --oauth-callback <file> <url>`; that copy writes the URL to
//!   `<file>` and exits ([`relay_if_asked`]). Dropping the receiver restores
//!   the previous handler. A journal in
//!   `~/.dove/oauth-callback/<scheme>/journal.json` lets the next login
//!   restore it after a crash, without overwriting a handler someone else
//!   changed meanwhile.
//! - Linux: dove writes a hidden desktop entry for the scheme
//!   (`~/.local/share/applications/dove-url-<scheme>.desktop`) and makes it
//!   the scheme's handler with `xdg-mime` when no other app is; dropping the
//!   receiver deletes the entry and takes dove's default out of
//!   `mimeapps.list`. An installed `dove.desktop` also advertises `zcode://`.
//!   The launched copy forwards the URL over a socket in `XDG_RUNTIME_DIR`
//!   that the waiting login owns.
//! - macOS: the app bundle's `Info.plist` declares the scheme
//!   (`CFBundleURLTypes`), so the system hands the URL to the running dove
//!   as an open-URL event; dove passes those to [`deliver`]. Outside a bundle
//!   there is no handler.
//!
//! Wherever none of this works, the login takes the pasted redirect URL.

use std::{
    ffi::OsString,
    fmt::Display,
    fs,
    io::Write as _,
    path::Path,
};

use crate::{Error, Result};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(windows)]
use windows as imp;

/// The argument of the launched copy: `--oauth-callback <file> <url>`.
pub const RELAY_ARG: &str = "--oauth-callback";
const CALLBACK_FILE: &str = "callback.url";

/// When this process is a copy the desktop launched to hand over a URL:
/// forward it to the waiting login and say `true`, so `main` exits before
/// starting the app.
pub fn relay_if_asked() -> bool {
    let mut args = std::env::args_os().skip(1);
    let Some(arg) = args.next() else { return false };
    if arg == RELAY_ARG {
        if let Err(err) = relay(args) {
            log::error!("URL callback relay: {err}");
        }
        return true;
    }
    imp::relay_if_asked(&arg, args)
}

/// The relay body: exactly a callback file and a URL.
fn relay(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let (Some(file), Some(url), None) = (args.next(), args.next(), args.next()) else {
        return Err(Error::Os(format!("usage: dove {RELAY_ARG} CALLBACK_FILE CALLBACK_URL")));
    };
    let url = url.into_string().map_err(|_| Error::Os("the callback URL is not UTF-8".into()))?;
    publish_once(Path::new(&file), url.as_bytes())
}

/// Write `bytes` to `path` atomically, once: a second callback (a reload, a
/// stray click) never replaces the first.
fn publish_once(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.file_name().is_none_or(|name| name != CALLBACK_FILE) {
        return Err(Error::Os("not an OAuth callback file".into()));
    }
    let dir = path.parent().context(|| "the callback file has no folder".into())?;
    if !dir.is_dir() {
        return Err(Error::Os("no OAuth login is waiting for this callback".into()));
    }
    if path.exists() {
        return Ok(());
    }
    let temp = dir.join(format!("{CALLBACK_FILE}.{}.tmp", std::process::id()));
    {
        let mut file = fs::File::create_new(&temp).context(|| format!("creating {}", temp.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    // Hard link instead of rename: it fails when the target exists, so the
    // first published callback wins.
    let linked = fs::hard_link(&temp, path);
    let _ = fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err).context(|| format!("publishing {}", path.display())),
    }
}

/// The URL published at `path`, once: the slot is cleared, so a callback
/// from the current login can follow a stale one.
#[cfg(any(windows, test))]
fn take_published(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let _ = fs::remove_file(path);
    let url = text.trim();
    (!url.is_empty()).then(|| url.to_owned())
}

/// `true` for a scheme dove may register: RFC 3986 syntax, never `http(s)`
/// or `file`.
pub fn valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "file" | "ms-settings")
        && scheme.len() <= 64
}

/// The scheme of `url` when it is one dove may handle.
#[cfg_attr(windows, allow(dead_code))]
fn scheme_of(url: &str) -> Option<&str> {
    url.split_once("://").map(|(scheme, _)| scheme).filter(|scheme| valid_scheme(scheme))
}

/// A `mimeapps.list` (`text`) without desktop entry `id` among `mime`'s
/// handlers, in every section; a line left with none goes. `None` when no
/// line names it.
#[cfg(any(target_os = "linux", test))]
fn without_handler(text: &str, mime: &str, id: &str) -> Option<String> {
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let ending = &line[content.len()..];
        if let Some((key, value)) = content.split_once('=')
            && key.trim() == mime
            && value.split(';').any(|entry| entry.trim() == id)
        {
            changed = true;
            let kept: Vec<&str> = value.split(';').map(str::trim).filter(|entry| !entry.is_empty() && *entry != id).collect();
            if !kept.is_empty() {
                let close = if value.trim_end().ends_with(';') { ";" } else { "" };
                out.push_str(&format!("{key}={}{close}{ending}", kept.join(";")));
            }
            continue;
        }
        out.push_str(line);
    }
    changed.then_some(out)
}

/// The URLs the system handed to this app (macOS open-URL events): those
/// of a waiting [`Receiver`]'s scheme go to it. `false` when none waits for
/// `url`. Elsewhere URLs arrive through [`relay_if_asked`] instead.
pub fn deliver(url: &str) -> bool {
    imp::deliver(url)
}

/// The handler for one scheme, waiting for one callback URL until dropped.
pub struct Receiver(imp::Receiver);

impl Receiver {
    /// Handle `scheme` until the receiver drops. `Ok(None)` when this OS (or
    /// this session: no `XDG_RUNTIME_DIR`, no app bundle) can't deliver it.
    pub fn start(scheme: &str) -> Result<Option<Self>> {
        if !valid_scheme(scheme) {
            return Err(Error::Os(format!("refusing to register the {scheme:?} URL scheme")));
        }
        Ok(imp::Receiver::start(scheme)?.map(Self))
    }

    /// The next callback URL, if one came.
    pub fn take(&self) -> Option<String> {
        self.0.take()
    }
}

/// `anyhow`-style context for this module's errors.
trait Context<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: Display> Context<T> for std::result::Result<T, E> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|err| Error::Os(format!("{}: {err}", what())))
    }
}

impl<T> Context<T> for Option<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T> {
        self.ok_or_else(|| Error::Os(what()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    pub(super) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-scheme-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn schemes_are_validated() {
        assert!(valid_scheme("zcode"));
        assert!(valid_scheme("vscode"));
        assert!(!valid_scheme("https"));
        assert!(!valid_scheme("1abc"));
        assert!(!valid_scheme("a b"));
        assert!(!valid_scheme(""));
        assert_eq!(scheme_of("ZCODE://zai-auth/callback?code=1"), Some("ZCODE"));
        assert_eq!(scheme_of("https://example.com"), None);
        assert_eq!(scheme_of("/code/kestrel"), None);
    }

    #[test]
    fn relay_publishes_once() {
        let dir = temp_dir("relay");
        let file = dir.join(CALLBACK_FILE);
        let args = |url: &str| vec![file.clone().into_os_string(), OsString::from(url)].into_iter();
        relay(args("zcode://zai-auth/callback?code=first&state=s")).unwrap();
        relay(args("zcode://zai-auth/callback?code=second&state=s")).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "zcode://zai-auth/callback?code=first&state=s");
        assert!(relay(vec![file.clone().into_os_string()].into_iter()).is_err());
        assert!(publish_once(&dir.join("other.txt"), b"x").is_err());
        assert!(publish_once(&dir.join("gone").join(CALLBACK_FILE), b"x").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn consuming_a_callback_frees_the_slot_for_the_next_redirect() {
        let dir = temp_dir("slot");
        let file = dir.join(CALLBACK_FILE);
        let send = |url: &str| relay([file.clone().into_os_string(), OsString::from(url)].into_iter()).unwrap();
        let stale = "zcode://zai-auth/callback?code=old&state=previous";
        let current = "zcode://zai-auth/callback?code=new&state=current";
        send(stale);
        assert_eq!(take_published(&file).as_deref(), Some(stale));
        send(current);
        assert_eq!(take_published(&file).as_deref(), Some(current));
        assert_eq!(take_published(&file), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ending_a_login_gives_the_scheme_back() {
        let mime = "x-scheme-handler/zcode";
        let id = "dove-url-zcode.desktop";
        let list = "[Default Applications]\nx-scheme-handler/zcode=dove-url-zcode.desktop\ntext/plain=gedit.desktop\n\n\
            [Added Associations]\r\nx-scheme-handler/zcode=zcode.desktop;dove-url-zcode.desktop;\r\n";
        assert_eq!(
            without_handler(list, mime, id).as_deref(),
            Some("[Default Applications]\ntext/plain=gedit.desktop\n\n[Added Associations]\r\nx-scheme-handler/zcode=zcode.desktop;\r\n")
        );
        // Another app's choice, and dove's entry for another scheme, stay.
        assert_eq!(without_handler("[Default Applications]\nx-scheme-handler/zcode=zcode.desktop\n", mime, id), None);
        assert_eq!(without_handler("[Default Applications]\nx-scheme-handler/other=dove-url-zcode.desktop\n", mime, id), None);
    }
}
