//! File versions. A version names the exact bytes of a file: `v` and six
//! base-32 characters of their hash. `read` ends with one, every edit and
//! write result shows the new one, and `lines`/`block` edits and overwriting
//! writes cite the one they were based on.
//!
//! [`EditStore`] remembers the text of versions the session was shown, so
//! an edit based on an older version can be checked line by line against
//! what the agent actually saw. It also keeps when the session's commands
//! ran, so a file one of them made or changed counts as the session's own.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use xxhash_rust::xxh64::{Xxh64, xxh64};

/// Characters after the `v`. Six base-32 characters are 30 bits: two
/// versions of the same file collide about once in a billion, and the
/// version stays short enough to copy without mistakes.
pub const VERSION_CHARS: usize = 6;

/// Crockford's base-32 digits: no I, L, O or U, so a version read aloud or
/// retyped in lower case still parses.
const DIGITS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn spell(hash: u64) -> String {
    let mut out = String::with_capacity(VERSION_CHARS + 1);
    out.push('v');
    for at in 0..VERSION_CHARS {
        out.push(DIGITS[((hash >> (5 * at)) & 31) as usize] as char);
    }
    out
}

/// The version of a file whose bytes are `bytes`.
pub fn file_version(bytes: &[u8]) -> String {
    spell(xxh64(bytes, 0))
}

/// A version computed piece by piece, for files read in pieces.
#[derive(Default)]
pub struct VersionHasher(Xxh64);

impl VersionHasher {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub fn finish(&self) -> String {
        spell(self.0.digest())
    }
}

/// A version as an agent wrote it, in canonical form: `v` optional, case
/// ignored, `i`/`l` read as 1 and `o` as 0 (Crockford). `None` when it isn't
/// one.
pub fn parse_version(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let body = raw.strip_prefix(['v', 'V']).unwrap_or(raw);
    if body.chars().count() != VERSION_CHARS {
        return None;
    }
    let mut out = String::from("v");
    for c in body.chars() {
        let c = match c.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            c => c,
        };
        if !c.is_ascii() || !DIGITS.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

/// Texts above this size are not remembered: 2 MiB is far beyond hand-written
/// source (the largest files in big repositories are a few hundred KB) and
/// what is above it is generated or data, where edits rely on their own
/// `expect` lines alone.
pub const MAX_REMEMBERED_BYTES: usize = 2 * 1024 * 1024;
/// Versions remembered per file. Every edit makes a new version the agent
/// sees, so this is about how far back an edit can be based: an agent that
/// edits the same file five times without reading it again is rare.
const VERSIONS_PER_FILE: usize = 6;
/// All remembered text together. A long session touches a few hundred files
/// of tens of KB; 48 MiB keeps all of that and bounds the worst case
/// (many large files) to a size a desktop does not notice.
const MAX_TOTAL_BYTES: usize = 48 * 1024 * 1024;
/// A file time this close to a command's run still counts as during it:
/// some filesystems keep whole seconds.
const COMMAND_SLACK: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Inner {
    files: HashMap<PathBuf, VecDeque<(String, Arc<str>)>>,
    /// Every remembered version, oldest first, for eviction.
    order: VecDeque<(PathBuf, String)>,
    bytes: usize,
}

/// Versions this session (and its subagents) were shown, with their text
/// (LF line endings, no BOM). Keys are canonical paths, compared without
/// regard to case on Windows.
#[derive(Default)]
pub struct EditStore {
    inner: Mutex<Inner>,
    /// When the session's commands (bash) ran: start and end, `None` while
    /// one still runs.
    commands: Mutex<Vec<(SystemTime, Option<SystemTime>)>>,
}

/// A command of the session running; its end is noted when this drops.
pub struct CommandRun<'a> {
    store: &'a EditStore,
    index: usize,
}

impl Drop for CommandRun<'_> {
    fn drop(&mut self) {
        let mut commands = self.store.commands.lock().unwrap_or_else(PoisonError::into_inner);
        commands[self.index].1 = Some(SystemTime::now());
    }
}

fn fold(key: &Path) -> PathBuf {
    if cfg!(windows) { PathBuf::from(key.to_string_lossy().to_lowercase()) } else { key.to_path_buf() }
}

impl EditStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember that the file at `key` was shown with bytes `raw`; returns
    /// its version. Non-UTF-8 and oversized files are versioned but not
    /// remembered.
    pub fn seen(&self, key: &Path, raw: &[u8]) -> String {
        let version = file_version(raw);
        if raw.len() <= MAX_REMEMBERED_BYTES
            && let Ok(text) = std::str::from_utf8(raw)
        {
            let text = crate::tools::util::TextFile::decode(text.to_owned()).text;
            self.remember(key, &version, &text);
        }
        version
    }

    /// Remember `text` (LF) as version `version` of `key`.
    pub fn remember(&self, key: &Path, version: &str, text: &str) {
        if text.len() > MAX_REMEMBERED_BYTES {
            return;
        }
        let key = fold(key);
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let inner = &mut *inner;
        let versions = inner.files.entry(key.clone()).or_default();
        if versions.iter().any(|(known, _)| known == version) {
            return;
        }
        versions.push_back((version.to_owned(), Arc::from(text)));
        inner.bytes += text.len();
        inner.order.push_back((key.clone(), version.to_owned()));
        if versions.len() > VERSIONS_PER_FILE
            && let Some((old, text)) = versions.pop_front()
        {
            inner.bytes -= text.len();
            inner.order.retain(|(path, known)| !(path == &key && *known == old));
        }
        while inner.bytes > MAX_TOTAL_BYTES {
            let Some((path, old)) = inner.order.pop_front() else { break };
            if let Some(versions) = inner.files.get_mut(&path)
                && let Some(at) = versions.iter().position(|(known, _)| *known == old)
                && let Some((_, text)) = versions.remove(at)
            {
                inner.bytes -= text.len();
            }
        }
    }

    /// The text of version `version` of `key`, when it was shown.
    pub fn text_of(&self, key: &Path, version: &str) -> Option<Arc<str>> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.files.get(&fold(key))?.iter().find(|(known, _)| known == version).map(|(_, text)| text.clone())
    }

    /// Whether any version of `key` was shown.
    pub fn knows(&self, key: &Path) -> bool {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.files.get(&fold(key)).is_some_and(|versions| !versions.is_empty())
    }

    /// Notes that one of the session's commands starts now, until the
    /// returned guard drops.
    pub fn command_started(&self) -> CommandRun<'_> {
        let mut commands = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        commands.push((SystemTime::now(), None));
        CommandRun { store: self, index: commands.len() - 1 }
    }

    /// Whether one of the session's commands was running at `at` (a file's
    /// time).
    pub fn during_command(&self, at: SystemTime) -> bool {
        let commands = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        commands.iter().any(|(start, end)| at + COMMAND_SLACK >= *start && end.is_none_or(|end| at <= end + COMMAND_SLACK))
    }
}
