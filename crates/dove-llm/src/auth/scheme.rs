//! Custom-scheme OAuth callbacks (`zcode://zai-auth/callback`).
//!
//! Some providers only accept a desktop-app redirect (Z.AI allowlists ZCode's
//! `zcode://` and rejects every loopback URI).
//!
//! On Windows, dove temporarily registers under `HKCU\Software\Classes\<scheme>`.
//! The browser launches `dove.exe --oauth-callback <file> <url>`; the helper
//! writes the URL to `<file>` and exits. Dropping the receiver restores the
//! previous handler. A journal in `~/.dove/oauth-callback/<scheme>/journal.json`
//! lets the next login restore it after a crash, without overwriting a handler
//! changed by someone else in the meantime.
//!
//! On Linux, `dove.desktop` advertises `zcode://` without changing a user's
//! default handler. If selected by the desktop, `dove <url>` forwards the
//! URL over a socket owned by the waiting login and exits.
//! Pasting the redirect URL works on all platforms.

use std::{
    ffi::OsString,
    fs,
    io::Write as _,
    path::Path,
};
#[cfg(any(windows, test))]
use std::path::PathBuf;

use anyhow::Context as _;

#[cfg(target_os = "linux")]
mod linux;

/// The relay argument dove's `main` recognizes.
pub const RELAY_ARG: &str = "--oauth-callback";
const CALLBACK_FILE: &str = "callback.url";

/// Forward a desktop callback to the waiting login and report `true` so
/// `main` exits before starting the app.
pub fn relay_if_asked() -> bool {
    let mut args = std::env::args_os().skip(1);
    let Some(arg) = args.next() else { return false };
    if arg == RELAY_ARG {
        if let Err(err) = relay(args) {
            log::error!("OAuth callback relay: {err:#}");
        }
        return true;
    }
    #[cfg(target_os = "linux")]
    if let Some(url) = arg.to_str().filter(|url| linux::is_callback(url)) {
        if let Err(err) = linux::relay(url) {
            log::warn!("OAuth callback relay: {err:#}");
        }
        return true;
    }
    false
}

/// The relay body: exactly a callback file and a URL.
pub(crate) fn relay(mut args: impl Iterator<Item = OsString>) -> anyhow::Result<()> {
    let (Some(file), Some(url), None) = (args.next(), args.next(), args.next()) else {
        anyhow::bail!("usage: dove {RELAY_ARG} CALLBACK_FILE CALLBACK_URL");
    };
    let url = url.into_string().map_err(|_| anyhow::anyhow!("the callback URL is not UTF-8"))?;
    publish_once(Path::new(&file), url.as_bytes())
}

/// Write `bytes` to `path` atomically, once: a second callback (a reload, a
/// stray click) never replaces the first.
pub(crate) fn publish_once(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(path.file_name().is_some_and(|name| name == CALLBACK_FILE), "not an OAuth callback file");
    let dir = path.parent().context("the callback file has no folder")?;
    anyhow::ensure!(dir.is_dir(), "no OAuth login is waiting for this callback");
    if path.exists() {
        return Ok(());
    }
    let temp = dir.join(format!("{CALLBACK_FILE}.{}.tmp", std::process::id()));
    {
        let mut file = fs::File::create_new(&temp).with_context(|| format!("creating {}", temp.display()))?;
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
        Err(err) => Err(err).with_context(|| format!("publishing {}", path.display())),
    }
}

#[cfg(any(windows, test))]
fn take_published(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    // Clear the slot so a callback from the current login can follow a stale one.
    let _ = fs::remove_file(path);
    let url = text.trim();
    (!url.is_empty()).then(|| url.to_owned())
}

/// `true` for a scheme dove may register: RFC 3986 syntax, never `http(s)`
/// or `file`.
pub(crate) fn valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "file" | "ms-settings")
        && scheme.len() <= 64
}

/// A registered scheme handler waiting for one callback URL.
pub struct SchemeReceiver {
    #[cfg(windows)]
    dir: PathBuf,
    #[cfg(windows)]
    transaction: windows::Transaction,
    #[cfg(target_os = "linux")]
    receiver: linux::Receiver,
}

impl SchemeReceiver {
    /// Listen for a callback until the receiver drops. `Ok(None)` when
    /// there is no native receiver for this platform or scheme.
    pub fn start(scheme: &str) -> anyhow::Result<Option<Self>> {
        anyhow::ensure!(valid_scheme(scheme), "refusing to register the {scheme:?} URL scheme");
        #[cfg(windows)]
        {
            let root = dove_home::home_dir().context("no home folder")?.join(".dove").join("oauth-callback");
            let helper = std::env::current_exe().context("locating dove's executable")?;
            Self::start_in(scheme, &root, &helper)
        }
        #[cfg(target_os = "linux")]
        {
            Ok(linux::Receiver::start(scheme)?.map(|receiver| Self { receiver }))
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        Ok(None)
    }

    #[cfg(windows)]
    fn start_in(scheme: &str, root: &Path, helper: &Path) -> anyhow::Result<Option<Self>> {
        let dir = root.join(scheme.to_ascii_lowercase());
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        // A dove that crashed mid-login left its registration: undo it first.
        windows::recover(scheme, &dir, helper)?;
        let _ = fs::remove_file(dir.join(CALLBACK_FILE));
        let transaction = windows::Transaction::begin(scheme, &dir, helper)?;
        Ok(Some(Self { dir, transaction }))
    }

    /// Consume the next published callback URL.
    pub fn take(&self) -> Option<String> {
        #[cfg(windows)]
        {
            take_published(&self.dir.join(CALLBACK_FILE))
        }
        #[cfg(target_os = "linux")]
        {
            self.receiver.take()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        None
    }

    #[cfg(all(windows, test))]
    pub(crate) fn callback_file(&self) -> PathBuf {
        self.dir.join(CALLBACK_FILE)
    }
}

#[cfg(windows)]
impl Drop for SchemeReceiver {
    fn drop(&mut self) {
        if let Err(err) = self.transaction.end() {
            log::warn!("OAuth callback: restoring the previous URL handler failed (kept the journal): {err:#}");
        }
        let _ = fs::remove_file(self.dir.join(CALLBACK_FILE));
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        ffi::{OsStr, OsString},
        fs, io,
        os::windows::ffi::{OsStrExt as _, OsStringExt as _},
        path::{Component, Path, PathBuf, Prefix},
        ptr,
    };

    use anyhow::{Context as _, bail};
    use serde::{Deserialize, Serialize};
    use windows_sys::Win32::UI::Shell::{
        ASSOCF_IS_PROTOCOL, ASSOCF_NOFIXUPS, ASSOCF_VERIFY, ASSOCSTR_COMMAND, AssocQueryStringW, SHCNE_ASSOCCHANGED,
        SHCNF_FLUSH, SHCNF_IDLIST, SHChangeNotify,
    };
    use winreg::{
        RegKey, RegValue,
        enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, RegType},
    };

    use super::{CALLBACK_FILE, RELAY_ARG};

    const SNAPSHOT_VERSION: u32 = 1;
    const MARKER_NAME: &str = "dove OAuth Callback Transaction";
    const JOURNAL: &str = "journal.json";
    const ERROR_DIR_NOT_EMPTY: i32 = 145;

    /// The HKCU state before registration.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Snapshot {
        version: u32,
        scheme: String,
        id: String,
        keys: Vec<KeySnapshot>,
        values: Vec<ValueSnapshot>,
    }

    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct KeySnapshot {
        path: String,
        present: bool,
    }

    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct ValueSnapshot {
        path: String,
        name: String,
        value: Option<RawValue>,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct RawValue {
        value_type: u32,
        bytes: Vec<u8>,
    }

    /// `[root, shell, open, command]` keys and `[root default, URL Protocol,
    /// command default, marker]` values.
    struct Layout {
        root: String,
        paths: [String; 4],
        values: [(String, String); 4],
    }

    impl Layout {
        fn new(scheme: &str) -> Self {
            let root = format!("Software\\Classes\\{scheme}");
            let shell = format!("{root}\\shell");
            let open = format!("{shell}\\open");
            let command = format!("{open}\\command");
            Self {
                root: root.clone(),
                paths: [root.clone(), shell, open, command.clone()],
                values: [
                    (root.clone(), String::new()),
                    (root.clone(), "URL Protocol".to_owned()),
                    (command, String::new()),
                    (root, MARKER_NAME.to_owned()),
                ],
            }
        }
    }

    pub(super) struct Transaction {
        scheme: String,
        dir: PathBuf,
        helper: PathBuf,
        snapshot: Option<Snapshot>,
    }

    impl Transaction {
        /// Journal the current state, then point the scheme at dove.
        pub(super) fn begin(scheme: &str, dir: &Path, helper: &Path) -> anyhow::Result<Self> {
            refuse_protected_default(scheme)?;
            let snapshot = prepare(scheme)?;
            let journal = dir.join(JOURNAL);
            fs::write(&journal, serde_json::to_vec(&snapshot)?)
                .with_context(|| format!("writing {}", journal.display()))?;
            let mut transaction =
                Self { scheme: scheme.to_owned(), dir: dir.to_owned(), helper: helper.to_owned(), snapshot: Some(snapshot) };
            if let Err(err) = transaction.activate() {
                if let Err(restore) = transaction.end() {
                    log::warn!("OAuth callback: undoing a failed registration: {restore:#}");
                }
                return Err(err);
            }
            Ok(transaction)
        }

        fn activate(&self) -> anyhow::Result<()> {
            let snapshot = self.snapshot.as_ref().context("transaction already ended")?;
            let command = relay_command(&self.helper, &self.dir.join(CALLBACK_FILE))?;
            let owned = owned_values(&self.scheme, &snapshot.id, &command);
            // The marker goes in first, so a crash after any later write is
            // recognizably ours.
            for (index, desired) in owned.iter().enumerate().rev() {
                let before = &snapshot.values[index];
                if read_value(&before.path, &before.name)? != before.value {
                    bail!("HKCU\\{} value {:?} changed during OAuth callback registration", before.path, before.name);
                }
                write_value(&before.path, &before.name, desired)?;
            }
            refuse_protected_default(&self.scheme)?;
            notify_association_changed();
            let effective = effective_command(&self.scheme)?;
            if effective != command {
                bail!("Windows did not select dove as the {:?} URL handler", self.scheme);
            }
            Ok(())
        }

        /// Restore the journaled state and drop the journal.
        pub(super) fn end(&mut self) -> anyhow::Result<()> {
            let Some(snapshot) = self.snapshot.take() else { return Ok(()) };
            restore(&self.scheme, &snapshot, &self.helper, &self.dir)?;
            let _ = fs::remove_file(self.dir.join(JOURNAL));
            Ok(())
        }
    }

    /// Undo a registration a crashed dove left behind.
    pub(super) fn recover(scheme: &str, dir: &Path, helper: &Path) -> anyhow::Result<()> {
        let journal = dir.join(JOURNAL);
        let Ok(bytes) = fs::read(&journal) else { return Ok(()) };
        let snapshot: Snapshot = match serde_json::from_slice(&bytes) {
            Ok(snapshot) => snapshot,
            Err(err) => {
                log::warn!("OAuth callback: dropping an unreadable journal {}: {err}", journal.display());
                let _ = fs::remove_file(&journal);
                return Ok(());
            }
        };
        restore(scheme, &snapshot, helper, dir)
            .context("restoring the URL handler a previous dove login left registered")?;
        let _ = fs::remove_file(&journal);
        Ok(())
    }

    fn new_id() -> String {
        let mut bytes = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rng(), &mut bytes);
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn prepare(scheme: &str) -> anyhow::Result<Snapshot> {
        let layout = Layout::new(scheme);
        let keys = layout
            .paths
            .iter()
            .map(|path| Ok(KeySnapshot { path: path.clone(), present: key_exists(path)? }))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let values = layout
            .values
            .iter()
            .map(|(path, name)| Ok(ValueSnapshot { path: path.clone(), name: name.clone(), value: read_value(path, name)? }))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Snapshot { version: SNAPSHOT_VERSION, scheme: scheme.to_owned(), id: new_id(), keys, values })
    }

    fn validate_snapshot(scheme: &str, snapshot: &Snapshot) -> anyhow::Result<Layout> {
        let layout = Layout::new(scheme);
        let keys_ok = snapshot.keys.len() == 4 && snapshot.keys.iter().zip(&layout.paths).all(|(key, path)| key.path == *path);
        let values_ok = snapshot.values.len() == 4
            && snapshot
                .values
                .iter()
                .zip(&layout.values)
                .all(|(value, (path, name))| value.path == *path && value.name == *name);
        if snapshot.version != SNAPSHOT_VERSION || !snapshot.scheme.eq_ignore_ascii_case(scheme) || !keys_ok || !values_ok {
            bail!("invalid OAuth callback registry journal");
        }
        Ok(layout)
    }

    /// Restore only values that are provably still ours.
    fn restore(scheme: &str, snapshot: &Snapshot, helper: &Path, dir: &Path) -> anyhow::Result<()> {
        let layout = validate_snapshot(scheme, snapshot)?;
        let command = relay_command(helper, &dir.join(CALLBACK_FILE))?;
        let owned = owned_values(scheme, &snapshot.id, &command);
        let marker_current = read_value(&layout.root, MARKER_NAME)?;
        if marker_current == snapshot.values[3].value {
            // The marker never landed: nothing of ours to undo beyond empty keys.
            cleanup_created_keys(snapshot)?;
            notify_association_changed();
            return Ok(());
        }
        if marker_current.as_ref() != Some(&owned[3]) {
            bail!("the OAuth callback ownership marker changed; left HKCU\\{} untouched", layout.root);
        }
        let mut conflicts = Vec::new();
        for (entry, ours) in snapshot.values.iter().zip(&owned).take(3) {
            let current = read_value(&entry.path, &entry.name)?;
            if current.as_ref() == Some(ours) {
                restore_value(entry)?;
            } else if current != entry.value {
                conflicts.push(format!("HKCU\\{} value {:?}", entry.path, entry.name));
            }
        }
        if !conflicts.is_empty() {
            notify_association_changed();
            bail!("kept externally changed {}; the journal stays", conflicts.join(", "));
        }
        restore_value(&snapshot.values[3])?;
        cleanup_created_keys(snapshot)?;
        notify_association_changed();
        Ok(())
    }

    fn owned_values(scheme: &str, id: &str, command: &OsStr) -> [RawValue; 4] {
        [
            reg_sz(OsStr::new(&format!("URL:{scheme} Protocol"))),
            reg_sz(OsStr::new("")),
            reg_sz(command),
            reg_sz(OsStr::new(id)),
        ]
    }

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
    }

    fn key_exists(path: &str) -> anyhow::Result<bool> {
        match hkcu().open_subkey_with_flags(path, KEY_READ) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err).with_context(|| format!("inspecting HKCU\\{path}")),
        }
    }

    fn read_value(path: &str, name: &str) -> anyhow::Result<Option<RawValue>> {
        let key = match hkcu().open_subkey_with_flags(path, KEY_READ) {
            Ok(key) => key,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("opening HKCU\\{path}")),
        };
        match key.get_raw_value(name) {
            Ok(value) => Ok(Some(RawValue { value_type: value.vtype as u32, bytes: value.bytes })),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("reading HKCU\\{path} value {name:?}")),
        }
    }

    fn write_value(path: &str, name: &str, value: &RawValue) -> anyhow::Result<()> {
        let (key, _) = hkcu()
            .create_subkey_with_flags(path, KEY_READ | KEY_WRITE)
            .with_context(|| format!("creating HKCU\\{path}"))?;
        let value = RegValue { bytes: value.bytes.clone(), vtype: reg_type(value.value_type)? };
        key.set_raw_value(name, &value).with_context(|| format!("writing HKCU\\{path} value {name:?}"))
    }

    fn restore_value(entry: &ValueSnapshot) -> anyhow::Result<()> {
        if let Some(value) = &entry.value {
            return write_value(&entry.path, &entry.name, value);
        }
        let key = match hkcu().open_subkey_with_flags(&entry.path, KEY_READ | KEY_WRITE) {
            Ok(key) => key,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err).with_context(|| format!("opening HKCU\\{}", entry.path)),
        };
        match key.delete_value(&entry.name) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("removing HKCU\\{} value {:?}", entry.path, entry.name)),
        }
    }

    fn cleanup_created_keys(snapshot: &Snapshot) -> anyhow::Result<()> {
        for entry in snapshot.keys.iter().rev().filter(|entry| !entry.present) {
            delete_key_if_empty(&entry.path)?;
        }
        Ok(())
    }

    fn delete_key_if_empty(path: &str) -> anyhow::Result<()> {
        let key = match hkcu().open_subkey_with_flags(path, KEY_READ) {
            Ok(key) => key,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err).with_context(|| format!("inspecting HKCU\\{path}")),
        };
        let info = key.query_info().with_context(|| format!("inspecting HKCU\\{path}"))?;
        if info.sub_keys != 0 || info.values != 0 {
            return Ok(());
        }
        drop(key);
        let (parent, child) = path.rsplit_once('\\').context("refusing to remove a top-level key")?;
        let parent = match hkcu().open_subkey_with_flags(parent, KEY_READ | KEY_WRITE) {
            Ok(parent) => parent,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err).with_context(|| format!("opening HKCU\\{parent}")),
        };
        match parent.delete_subkey(child) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            // Someone filled it meanwhile: keep it.
            Err(err) if err.raw_os_error() == Some(ERROR_DIR_NOT_EMPTY) => Ok(()),
            Err(err) => Err(err).with_context(|| format!("removing empty HKCU\\{path}")),
        }
    }

    /// A per-user default-app choice (`UserChoice`) beats HKCU\Classes and
    /// can't be changed by an app: fall back to pasting.
    fn refuse_protected_default(scheme: &str) -> anyhow::Result<()> {
        let path = format!("Software\\Microsoft\\Windows\\Shell\\Associations\\UrlAssociations\\{scheme}\\UserChoice");
        match hkcu().open_subkey_with_flags(&path, KEY_READ) {
            Ok(_) => bail!(
                "Windows has a protected default app for {scheme}:// links; paste the redirect URL, or change the default in Windows Settings"
            ),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).context("inspecting the Windows default-app choice"),
        }
    }

    /// `ShellExecuteEx`, which browsers use for custom schemes, refuses
    /// verbatim (`\\?\`) paths: register a plain one.
    fn shell_path(path: &Path) -> anyhow::Result<PathBuf> {
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else { return Ok(path.to_path_buf()) };
        let mut shell = match prefix.kind() {
            Prefix::Disk(_) | Prefix::UNC(..) => return Ok(path.to_path_buf()),
            Prefix::VerbatimDisk(letter) => PathBuf::from(format!("{}:\\", char::from(letter.to_ascii_uppercase()))),
            Prefix::VerbatimUNC(server, share) => {
                let mut root = OsString::from(r"\\");
                root.push(server);
                root.push(r"\");
                root.push(share);
                root.push(r"\");
                PathBuf::from(root)
            }
            Prefix::Verbatim(_) | Prefix::DeviceNS(_) => {
                bail!("the Windows shell can't launch a URL handler stored under {}", path.display())
            }
        };
        shell.extend(components.filter(|component| !matches!(component, Component::RootDir)));
        Ok(shell)
    }

    /// `"<dove.exe>" --oauth-callback "<dir>\callback.url" "%1"`.
    pub(super) fn relay_command(helper: &Path, callback: &Path) -> anyhow::Result<OsString> {
        let helper = shell_path(helper)?;
        let callback = shell_path(callback)?;
        let has_nul = |path: &Path| path.as_os_str().encode_wide().any(|unit| unit == 0);
        if has_nul(&helper) || has_nul(&callback) {
            bail!("OAuth callback paths cannot contain NUL");
        }
        let mut units = quote_argument(helper.as_os_str());
        for arg in [OsStr::new(RELAY_ARG), callback.as_os_str(), OsStr::new("%1")] {
            units.push(u16::from(b' '));
            units.extend(quote_argument(arg));
        }
        if units.len() >= 32_767 {
            bail!("the OAuth callback command exceeds the CreateProcessW limit");
        }
        Ok(OsString::from_wide(&units))
    }

    fn quote_argument(value: &OsStr) -> Vec<u16> {
        let mut output = vec![u16::from(b'"')];
        let mut backslashes = 0usize;
        for unit in value.encode_wide() {
            if unit == u16::from(b'\\') {
                backslashes += 1;
                continue;
            }
            let count = if unit == u16::from(b'"') { backslashes * 2 + 1 } else { backslashes };
            output.extend(std::iter::repeat_n(u16::from(b'\\'), count));
            output.push(unit);
            backslashes = 0;
        }
        output.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes * 2));
        output.push(u16::from(b'"'));
        output
    }

    fn reg_sz(value: &OsStr) -> RawValue {
        let bytes = value.encode_wide().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
        RawValue { value_type: RegType::REG_SZ as u32, bytes }
    }

    fn reg_type(value_type: u32) -> anyhow::Result<RegType> {
        use RegType::*;
        Ok(match value_type {
            0 => REG_NONE,
            1 => REG_SZ,
            2 => REG_EXPAND_SZ,
            3 => REG_BINARY,
            4 => REG_DWORD,
            5 => REG_DWORD_BIG_ENDIAN,
            6 => REG_LINK,
            7 => REG_MULTI_SZ,
            8 => REG_RESOURCE_LIST,
            9 => REG_FULL_RESOURCE_DESCRIPTOR,
            10 => REG_RESOURCE_REQUIREMENTS_LIST,
            11 => REG_QWORD,
            _ => bail!("unsupported registry value type {value_type}"),
        })
    }

    fn notify_association_changed() {
        // SAFETY: SHCNE_ASSOCCHANGED takes no item pointers; null is valid.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST | SHCNF_FLUSH, ptr::null(), ptr::null()) }
    }

    /// The command Windows will actually run for `scheme:` links.
    pub(super) fn effective_command(scheme: &str) -> anyhow::Result<OsString> {
        let association: Vec<u16> = OsStr::new(scheme).encode_wide().chain(std::iter::once(0)).collect();
        let mut output = vec![0u16; 32_768];
        let mut length = output.len() as u32;
        // SAFETY: `association` is NUL-terminated; `output` holds `length` units.
        let result = unsafe {
            AssocQueryStringW(
                ASSOCF_IS_PROTOCOL | ASSOCF_NOFIXUPS | ASSOCF_VERIFY,
                ASSOCSTR_COMMAND,
                association.as_ptr(),
                ptr::null(),
                output.as_mut_ptr(),
                &mut length,
            )
        };
        if result < 0 {
            bail!("Windows could not resolve the {scheme}:// handler (HRESULT {:#010x})", result as u32);
        }
        let used = (length as usize).min(output.len());
        let end = output[..used].iter().position(|unit| *unit == 0).unwrap_or(used);
        Ok(OsString::from_wide(&output[..end]))
    }

    #[cfg(test)]
    pub(super) fn test_read_command(scheme: &str) -> Option<String> {
        let layout = Layout::new(scheme);
        let raw = read_value(&layout.values[2].0, "").ok()??;
        let units: Vec<u16> = raw.bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        Some(String::from_utf16_lossy(&units).trim_end_matches('\0').to_owned())
    }

    #[cfg(test)]
    pub(super) fn test_set_command(scheme: &str, command: &str) {
        let layout = Layout::new(scheme);
        write_value(&layout.values[0].0, "", &reg_sz(OsStr::new("URL:old"))).unwrap();
        write_value(&layout.values[1].0, "URL Protocol", &reg_sz(OsStr::new(""))).unwrap();
        write_value(&layout.values[2].0, "", &reg_sz(OsStr::new(command))).unwrap();
    }

    #[cfg(test)]
    pub(super) fn test_delete_tree(scheme: &str) {
        let _ = hkcu().delete_subkey_all(Layout::new(scheme).root);
    }

    #[cfg(test)]
    pub(super) fn test_exists(scheme: &str) -> bool {
        key_exists(&Layout::new(scheme).root).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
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
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CALLBACK_FILE);
        let send = |url: &str| relay([file.clone().into_os_string(), OsString::from(url)].into_iter()).unwrap();
        let stale = "zcode://zai-auth/callback?code=old&state=previous";
        let current = "zcode://zai-auth/callback?code=new&state=current";
        send(stale);
        assert_eq!(take_published(&file).as_deref(), Some(stale));
        send(current);
        assert_eq!(take_published(&file).as_deref(), Some(current));
        assert_eq!(take_published(&file), None);
    }

    /// Registers a throwaway scheme under HKCU, receives a relayed callback,
    /// and restores the previous handler on drop.
    #[cfg(windows)]
    #[test]
    fn windows_registration_round_trip() {
        let scheme = format!("dove-oauth-test-{}", std::process::id());
        windows::test_delete_tree(&scheme);
        let root = temp_dir("reg");
        let helper = std::env::current_exe().unwrap();

        // Fresh scheme: created, then removed entirely.
        let receiver = SchemeReceiver::start_in(&scheme, &root, &helper).unwrap().unwrap();
        let command = windows::test_read_command(&scheme).unwrap();
        assert!(command.contains(RELAY_ARG) && command.ends_with("\"%1\""), "{command}");
        assert_eq!(windows::effective_command(&scheme).unwrap().to_string_lossy(), command);
        assert_eq!(receiver.take(), None);
        let file = receiver.callback_file();
        relay(vec![file.into_os_string(), OsString::from(format!("{scheme}://cb?code=c&state=s"))].into_iter()).unwrap();
        assert_eq!(receiver.take().as_deref(), Some(format!("{scheme}://cb?code=c&state=s").as_str()));
        drop(receiver);
        assert!(!windows::test_exists(&scheme));

        // An existing handler (ZCode's) comes back exactly.
        windows::test_set_command(&scheme, "\"C:\\ZCode\\zcode.exe\" \"%1\"");
        let receiver = SchemeReceiver::start_in(&scheme, &root, &helper).unwrap().unwrap();
        assert_ne!(windows::test_read_command(&scheme).as_deref(), Some("\"C:\\ZCode\\zcode.exe\" \"%1\""));
        drop(receiver);
        assert_eq!(windows::test_read_command(&scheme).as_deref(), Some("\"C:\\ZCode\\zcode.exe\" \"%1\""));

        // A crash mid-login: the next start restores from the journal.
        let receiver = SchemeReceiver::start_in(&scheme, &root, &helper).unwrap().unwrap();
        std::mem::forget(receiver);
        let receiver = SchemeReceiver::start_in(&scheme, &root, &helper).unwrap().unwrap();
        drop(receiver);
        assert_eq!(windows::test_read_command(&scheme).as_deref(), Some("\"C:\\ZCode\\zcode.exe\" \"%1\""));

        windows::test_delete_tree(&scheme);
        let _ = fs::remove_dir_all(root);
    }
}
