//! Where a review is kept between runs.
//!
//! A git comparison keeps its review beside the repository, in
//! `<git dir>/dove-review/`, one review per thing compared (the working
//! tree, a commit, a branch against its base); an agent's change keeps it
//! in dove's own folder, beside its sessions, by the session's id and the
//! agent whose change it is ([`agent_review_name`]; a session with no saved
//! id keeps it in memory while dove runs: nothing could find it after a
//! restart). Every view of that change (the Changes pane, the watch view)
//! names the same store. The review itself is `dove-review`'s saved form
//! ([`Review::to_json`]).
//!
//! Beside it is what each file's new side held when its threads were last
//! anchored: the review's anchors count lines of that text, so a file that
//! changed while dove was closed is remapped from it when the review is
//! read again. Those texts are stored once each, by a hash of their
//! content, and dropped when no review of the folder names them any more.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use dove_review::Review;

use crate::changes::Who;

/// The folder of the saved texts, each named by a hash of its content.
const BASES: &str = "bases";
const REVIEW_SUFFIX: &str = ".review.json";
const BASES_SUFFIX: &str = ".bases.json";

/// A review as it is kept: the threads, and the text each file's anchors
/// count lines of.
#[derive(Clone, Debug, Default)]
pub(crate) struct Saved {
    pub review: Review,
    pub bases: HashMap<String, Arc<str>>,
}

/// Where one review is kept.
#[derive(Clone, Debug)]
pub(crate) enum Store {
    /// On disk: `<dir>/<name>.review.json`, its texts beside it.
    Disk { dir: PathBuf, name: String },
    /// In memory while dove runs: the review of an agent session with no
    /// saved id, which nothing finds again after a restart but which
    /// outlives the pane showing it (closed and opened again, it is back).
    Memory(Arc<Mutex<Option<Kept>>>),
}

/// A review kept in memory, in the form it would be written.
#[derive(Debug)]
pub(crate) struct Kept {
    json: String,
    bases: HashMap<String, Arc<str>>,
}

/// The name of the review of `who`'s change in a session. A lead's change
/// and everyone's are one change, and one review, until a worker edits
/// (`workers_edited`): the lead's review stays the lead's afterwards, and
/// everyone's change, which then holds more, has a review of its own.
pub(crate) fn agent_review_name(who: &Who, workers_edited: bool) -> &str {
    match who {
        Who::Lead => "lead",
        Who::Everyone if workers_edited => "everyone",
        Who::Everyone => "lead",
        Who::Worker(name) => name,
    }
}

impl Store {
    /// The review of a git comparison named `what`, in the repository at
    /// `root`. `None` when `root` is not a repository.
    pub fn beside_repository(root: &Path, what: &str) -> Option<Self> {
        let git = crate::projects::git_dir(root)?;
        Some(Self::Disk { dir: git.join("dove-review"), name: slug(what) })
    }

    /// The review of an agent's change, by its session's id.
    pub fn beside_sessions(config: &Path, session: &str, who: &str) -> Self {
        Self::Disk { dir: config.join("agent").join("reviews"), name: slug(&format!("{session}-{who}")) }
    }

    /// A review kept in memory, empty until it is first saved.
    pub fn in_memory() -> Self {
        Self::Memory(Arc::default())
    }

    /// Whether `other` is the same review: every view that shows it shows
    /// the same threads.
    pub fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Disk { dir, name }, Self::Disk { dir: other_dir, name: other_name }) => dir == other_dir && name == other_name,
            (Self::Memory(slot), Self::Memory(other)) => Arc::ptr_eq(slot, other),
            _ => false,
        }
    }

    /// Take the review saved as `older` when this one has none yet: a
    /// review that was kept under another name before.
    pub fn take_over(&self, older: &Self) -> io::Result<()> {
        let (Self::Disk { dir, name }, Self::Disk { dir: older_dir, name: older_name }) = (self, older) else {
            return Ok(());
        };
        let (to, from) = (Self::path(dir, name), Self::path(older_dir, older_name));
        if to.exists() || !from.exists() {
            return Ok(());
        }
        match fs::rename(Self::bases_path(older_dir, older_name), Self::bases_path(dir, name)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        fs::rename(from, to)
    }

    #[cfg(test)]
    fn at(dir: &Path, name: &str) -> Self {
        Self::Disk { dir: dir.to_path_buf(), name: slug(name) }
    }

    fn path(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!("{name}{REVIEW_SUFFIX}"))
    }

    fn bases_path(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!("{name}{BASES_SUFFIX}"))
    }

    /// Read the review. Nothing saved yet is an empty review.
    pub fn load(&self) -> Result<Saved, String> {
        let (dir, name) = match self {
            Self::Disk { dir, name } => (dir, name),
            Self::Memory(slot) => {
                return match slot.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    None => Ok(Saved::default()),
                    Some(kept) => Ok(Saved {
                        review: Review::from_json(&kept.json).map_err(|err| format!("{self}: {err}"))?,
                        bases: kept.bases.clone(),
                    }),
                };
            }
        };
        let (path, bases_path) = (Self::path(dir, name), Self::bases_path(dir, name));
        let json = match fs::read_to_string(&path) {
            Ok(json) => json,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Saved::default()),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        let review = Review::from_json(&json).map_err(|err| format!("{}: {err}", path.display()))?;
        let index: BTreeMap<String, String> = match fs::read_to_string(&bases_path) {
            Ok(json) => serde_json::from_str(&json).map_err(|err| format!("{}: {err}", bases_path.display()))?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(err) => return Err(format!("{}: {err}", bases_path.display())),
        };
        let mut bases = HashMap::new();
        for (path, hash) in index {
            // A text that went missing is taken from the file next time.
            if let Ok(text) = fs::read_to_string(dir.join(BASES).join(format!("{hash}.txt"))) {
                bases.insert(path, Arc::from(text));
            }
        }
        Ok(Saved { review, bases })
    }

    /// Write the review and the texts its anchors count lines of, then drop
    /// the texts no review of the folder names any more.
    pub fn save(&self, review_json: &str, bases: &HashMap<String, Arc<str>>) -> io::Result<()> {
        let (dir, name) = match self {
            Self::Disk { dir, name } => (dir, name),
            Self::Memory(slot) => {
                *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Kept { json: review_json.to_owned(), bases: bases.clone() });
                return Ok(());
            }
        };
        let texts = dir.join(BASES);
        fs::create_dir_all(&texts)?;
        let mut index = BTreeMap::new();
        for (path, text) in bases {
            let hash = hash_text(text);
            let file = texts.join(format!("{hash}.txt"));
            if !file.exists() {
                write_whole(&file, text.as_bytes())?;
            }
            index.insert(path.clone(), hash);
        }
        write_whole(&Self::bases_path(dir, name), serde_json::to_string(&index).map_err(io::Error::other)?.as_bytes())?;
        write_whole(&Self::path(dir, name), review_json.as_bytes())?;
        Self::forget_unused_texts(dir)
    }

    fn forget_unused_texts(dir: &Path) -> io::Result<()> {
        let mut named = HashSet::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.to_string_lossy().ends_with(BASES_SUFFIX)
                && let Ok(json) = fs::read_to_string(&path)
                && let Ok(index) = serde_json::from_str::<BTreeMap<String, String>>(&json)
            {
                named.extend(index.into_values());
            }
        }
        for entry in fs::read_dir(dir.join(BASES))? {
            let path = entry?.path();
            let stem = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
            if !named.contains(&stem) {
                fs::remove_file(&path)?;
            }
        }
        Ok(())
    }
}

/// Where it is kept, for messages: the review file, or "the review kept in
/// memory".
impl fmt::Display for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disk { dir, name } => write!(f, "{}", Self::path(dir, name).display()),
            Self::Memory(_) => f.write_str("the review kept in memory"),
        }
    }
}

/// Write `bytes` to `path` whole: to a file beside it, then moved over it.
fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let partial = path.with_extension("partial");
    fs::write(&partial, bytes)?;
    fs::rename(&partial, path)
}

/// A name that is safe as a file name: letters, digits, `.`, `-` and `_`
/// stay, anything else becomes `_`.
pub(crate) fn slug(what: &str) -> String {
    what.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect()
}

/// FNV-1a of `text`, as 16 hex digits.
fn hash_text(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_review::{Agent, Anchor, Side, ThreadId, Timestamp};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-review-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn review(text: &str) -> Review {
        let mut review = Review::new();
        let anchor = Anchor::capture("src/a.rs", Side::New, 1..2, text, 0);
        review.start_draft(ThreadId(1), anchor, Agent::new("a", "Worker"), Timestamp(5)).unwrap();
        review.edit_body(ThreadId(1), "Say why.").unwrap();
        review.add_to_review(ThreadId(1)).unwrap();
        review
    }

    #[test]
    fn names_are_safe_file_names() {
        assert_eq!(slug("working_tree"), "working_tree");
        assert_eq!(slug("branch feat/x..main"), "branch_feat_x..main");
        assert_eq!(slug("C:\\a b"), "C__a_b");
    }

    #[test]
    fn a_review_and_its_texts_come_back_as_they_were_saved() {
        let dir = scratch("round");
        let store = Store::at(&dir, "working tree");
        assert!(store.load().unwrap().review.threads().is_empty());
        let text = "a\nb\nc\n";
        let review = review(text);
        let bases = HashMap::from([("src/a.rs".to_owned(), Arc::<str>::from(text))]);
        store.save(&review.to_json().unwrap(), &bases).unwrap();
        let back = store.load().unwrap();
        assert_eq!(back.review, review);
        assert_eq!(back.bases, bases);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn texts_no_review_names_are_dropped_and_shared_ones_kept() {
        let dir = scratch("gc");
        let (one, two) = (Store::at(&dir, "one"), Store::at(&dir, "two"));
        let shared = HashMap::from([("src/a.rs".to_owned(), Arc::<str>::from("a\nb\n"))]);
        let json = review("a\nb\n").to_json().unwrap();
        one.save(&json, &shared).unwrap();
        two.save(&json, &shared).unwrap();
        let count = || fs::read_dir(dir.join(BASES)).unwrap().count();
        assert_eq!(count(), 1);
        // One review moves on to another text: the shared one is still named.
        let moved = HashMap::from([("src/a.rs".to_owned(), Arc::<str>::from("a\nB\n"))]);
        one.save(&json, &moved).unwrap();
        assert_eq!(count(), 2);
        // Once neither names it, it goes.
        two.save(&json, &moved).unwrap();
        assert_eq!(count(), 1);
        assert_eq!(one.load().unwrap().bases, moved);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lead_and_everyone_share_a_review_until_a_worker_edits() {
        let worker = Who::Worker("Worker".into());
        assert_eq!(agent_review_name(&Who::Lead, false), "lead");
        assert_eq!(agent_review_name(&Who::Everyone, false), "lead");
        assert_eq!(agent_review_name(&Who::Lead, true), "lead");
        assert_eq!(agent_review_name(&Who::Everyone, true), "everyone");
        assert_eq!(agent_review_name(&worker, false), "Worker");
        assert_eq!(agent_review_name(&worker, true), "Worker");
    }

    #[test]
    fn the_same_file_is_the_same_review() {
        let dir = scratch("same");
        let config = dir.join("config");
        let lead = Store::beside_sessions(&config, "s1", "lead");
        assert!(lead.is(&Store::beside_sessions(&config, "s1", "lead")));
        assert!(!lead.is(&Store::beside_sessions(&config, "s1", "Worker")));
        assert!(!lead.is(&Store::beside_sessions(&config, "s2", "lead")));
        let kept = Store::in_memory();
        assert!(kept.is(&kept.clone()));
        assert!(!kept.is(&Store::in_memory()));
        assert!(!kept.is(&lead));
    }

    #[test]
    fn a_review_saved_under_an_older_name_is_taken_over_once() {
        let dir = scratch("older");
        let (older, newer) = (Store::at(&dir, "s1-everyone"), Store::at(&dir, "s1-lead"));
        // Nothing saved under either name: nothing to take.
        newer.take_over(&older).unwrap();
        assert!(newer.load().unwrap().review.threads().is_empty());
        let text = "a\nb\nc\n";
        let review = review(text);
        let bases = HashMap::from([("src/a.rs".to_owned(), Arc::<str>::from(text))]);
        older.save(&review.to_json().unwrap(), &bases).unwrap();
        newer.take_over(&older).unwrap();
        let back = newer.load().unwrap();
        assert_eq!(back.review, review);
        assert_eq!(back.bases, bases);
        assert!(older.load().unwrap().review.threads().is_empty());
        // A review of its own is never replaced.
        let other = Store::at(&dir, "s1-other");
        other.save(&Review::new().to_json().unwrap(), &HashMap::new()).unwrap();
        newer.take_over(&other).unwrap();
        assert_eq!(newer.load().unwrap().review, review);
        let _ = fs::remove_dir_all(&dir);
    }
}
