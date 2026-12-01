//! Files on SSH hosts, for the explorer, the path popover and file panes.
//!
//! Their paths (`dove-ssh:<alias>/…`) resolve nowhere locally; these
//! functions answer for them over SFTP and return `None` for every other
//! path, so callers fall through to the local file system. Listings are
//! cached: a fresh one is served as is, a stale one at once while it's
//! re-read in the background (the explorer polls every two seconds), and
//! a missing one is waited for briefly.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use dove_remote::{
    host,
    sftp::{self, ConnState},
};

use crate::panes::explorer::DirEntry;

/// A listing younger than this is served without asking the host.
const FRESH: Duration = Duration::from_secs(2);
/// How long a folder never listed before may hold up the caller.
const LIST_WAIT: Duration = Duration::from_millis(1500);
/// Opening and saving a file wait this long.
const READ_WAIT: Duration = Duration::from_secs(10);
const WRITE_WAIT: Duration = Duration::from_secs(15);
/// Files larger than this are not opened (as for local files).
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

struct Listing {
    at: Instant,
    entries: Vec<DirEntry>,
    refreshing: bool,
}

static LISTINGS: LazyLock<Mutex<HashMap<PathBuf, Listing>>> = LazyLock::new(Mutex::default);

/// Whether `path` is on an SSH host.
pub(crate) fn is_ssh_path(path: &Path) -> bool {
    host::split_ssh_path(path).is_some()
}

/// The entries of an SSH folder, folders first, then by name ignoring
/// case; empty when it can't be read.
pub(crate) fn read_dir(path: &Path) -> Option<Vec<DirEntry>> {
    let (alias, posix) = host::split_ssh_path(path)?;
    let mut listings = LISTINGS.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(listing) = listings.get_mut(path) {
        if listing.at.elapsed() >= FRESH && !listing.refreshing {
            listing.refreshing = true;
            let path = path.to_path_buf();
            std::thread::spawn(move || {
                let fresh = fetch(&alias, &posix, &path, READ_WAIT);
                store(&path, fresh);
            });
        }
        return Some(listing.entries.clone());
    }
    drop(listings);
    let entries = fetch(&alias, &posix, path, LIST_WAIT);
    let shown = entries.as_ref().map(Vec::clone).unwrap_or_default();
    store(path, entries);
    Some(shown)
}

/// Keep a listing; a failed read keeps the previous one, or an empty one,
/// so a host that doesn't answer is asked again in the background rather
/// than holding up every caller.
fn store(path: &Path, entries: io::Result<Vec<DirEntry>>) {
    let mut listings = LISTINGS.lock().unwrap_or_else(|poison| poison.into_inner());
    match entries {
        Ok(entries) => {
            listings.insert(path.to_path_buf(), Listing { at: Instant::now(), entries, refreshing: false });
        }
        Err(err) => {
            log::debug!("listing {}: {err}", path.display());
            let listing = listings.entry(path.to_path_buf()).or_insert_with(|| Listing {
                at: Instant::now(),
                entries: Vec::new(),
                refreshing: false,
            });
            listing.refreshing = false;
            listing.at = Instant::now();
        }
    }
}

fn fetch(alias: &str, posix: &str, path: &Path, wait: Duration) -> io::Result<Vec<DirEntry>> {
    let mut entries: Vec<DirEntry> = sftp::pool()
        .read_dir(alias, posix, wait)?
        .into_iter()
        .filter(|entry| entry.name != ".git")
        .map(|entry| DirEntry {
            path: path.join(&entry.name),
            name: entry.name.into(),
            is_dir: entry.is_dir,
        })
        .collect();
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(entries)
}

/// The bytes of a file on an SSH host.
pub(crate) fn read(path: &Path) -> Option<Result<Vec<u8>, String>> {
    let (alias, posix) = host::split_ssh_path(path)?;
    let pool = sftp::pool();
    Some((|| {
        let meta = pool.metadata(&alias, &posix, READ_WAIT).map_err(|err| describe(&alias, err))?;
        if meta.is_dir {
            return Err("This is a folder".to_string());
        }
        if meta.len > MAX_FILE_BYTES {
            return Err(format!("{} MB is too large to open", meta.len / 1024 / 1024));
        }
        pool.read(&alias, &posix, READ_WAIT).map_err(|err| describe(&alias, err))
    })())
}

/// Write a file on an SSH host.
pub(crate) fn write(path: &Path, bytes: &[u8]) -> Option<io::Result<()>> {
    let (alias, posix) = host::split_ssh_path(path)?;
    let result = sftp::pool().write(&alias, &posix, bytes.to_vec(), WRITE_WAIT);
    if result.is_ok()
        && let Some(parent) = path.parent()
    {
        // The folder's listing may now be out of date (a new file, a size).
        LISTINGS.lock().unwrap_or_else(|poison| poison.into_inner()).remove(parent);
    }
    Some(result)
}

fn describe(alias: &str, err: io::Error) -> String {
    match err.kind() {
        io::ErrorKind::TimedOut => format!("{alias} didn't answer in time"),
        _ => err.to_string(),
    }
}

/// The remote home of `alias`, once connected.
pub(crate) fn home(alias: &str) -> Option<String> {
    match sftp::pool().state(alias) {
        ConnState::Ready { home, .. } => Some(home),
        _ => None,
    }
}

/// `posix` with the host's home shortened to `~`.
pub(crate) fn home_relative(alias: &str, posix: &str) -> String {
    match home(alias) {
        Some(home) if posix == home => "~".to_string(),
        Some(home) => match posix.strip_prefix(&home).filter(|rest| rest.starts_with('/')) {
            Some(rest) => format!("~{rest}"),
            None => posix.to_string(),
        },
        None => posix.to_string(),
    }
}
