//! What one dove sends another in a Live Share session: the payloads
//! `dove-share` carries as JSON, which it doesn't read.

use serde::{Deserialize, Serialize};

/// One message between two doves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum TeamPayload {
    /// This dove's work in the repository: on joining and whenever it
    /// changes. Large: sent on a bulk stream.
    Work(WorkState),
    /// This dove's live agents: on joining and whenever they change.
    Agents {
        agents: Vec<AgentInfo>,
    },
    /// Mail between agents.
    Mail(Mail),
    /// The bridge's own reachability check, answered by the receiving
    /// bridge without involving a model.
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
}

/// What a dove has changed in its repository, against where its branch
/// left the default branch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkState {
    pub repo: RepoIdentity,
    /// The branch checked out; `None` when HEAD is detached.
    pub branch: Option<String>,
    pub head: String,
    /// The default branch compared against (`origin/main`), when there is one.
    pub default_ref: Option<String>,
    /// Where HEAD left `default_ref` (their merge base); `None` without one.
    pub base: Option<String>,
    /// Commits on HEAD not on `default_ref`, and the other way round.
    pub ahead: u32,
    pub behind: u32,
    /// Every file changed against `base` (committed on the branch, staged,
    /// unstaged, untracked), at most [`MAX_FILES`].
    pub files: Vec<FileChange>,
    /// Files were left out to stay under the limits.
    pub truncated: bool,
    /// When this was collected (Unix ms).
    pub at_ms: u64,
    /// Per-sender monotonic sequence number (0 when omitted by an older peer).
    #[serde(default)]
    pub seq: u64,
}

/// The most files a [`WorkState`] lists.
pub const MAX_FILES: usize = 200;
/// The largest file whose text a [`WorkState`] carries.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// The most text, in all, one [`WorkState`] carries.
pub const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

impl WorkState {
    /// The change to `path` (repo-relative, `/`-separated), by its new or
    /// old path.
    pub fn file(&self, path: &str) -> Option<&FileChange> {
        self.files.iter().find(|file| file.path == path || file.old_path.as_deref() == Some(path))
    }

    /// Whether `self` is older than `current` from the same peer and should be
    /// discarded when bulk snapshots arrive out of order.
    pub fn is_older_than(&self, current: &WorkState) -> bool {
        if self.seq > 0 && current.seq > 0 {
            (self.seq, self.at_ms) < (current.seq, current.at_ms)
        } else {
            (self.at_ms, self.seq) < (current.at_ms, current.seq)
        }
    }
}

/// Which repository a dove works in, comparable across clones.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoIdentity {
    /// The remotes' URLs, [`normalize_remote`]d, `origin` first.
    pub remotes: Vec<String>,
    /// The root commit of the default branch's first-parent history: the
    /// same in every clone, remote or not.
    pub root: Option<String>,
}

impl RepoIdentity {
    /// Whether two doves work in the same repository: a remote in common,
    /// else the same root commit.
    pub fn same_repo(&self, other: &RepoIdentity) -> bool {
        if self.remotes.iter().any(|remote| other.remotes.contains(remote)) {
            return true;
        }
        self.root.is_some() && self.root == other.root
    }
}

/// A remote URL as `host/path`, lowercased, without scheme, user, port or
/// `.git`: `git@github.com:doveide/dove.git`,
/// `https://github.com/doveide/dove` and
/// `ssh://git@github.com:22/doveide/dove.git` are all
/// `github.com/doveide/dove`.
pub fn normalize_remote(url: &str) -> String {
    let url = url.trim();
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest.to_owned(),
        // scp-like `user@host:path`.
        None => url.replacen(':', "/", 1),
    };
    let rest = rest.rsplit_once('@').map_or(rest.as_str(), |(_, host)| host);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host);
    let path = path.trim_end_matches('/').trim_end_matches(".git").trim_matches('/');
    format!("{host}/{path}").to_lowercase()
}

/// One changed file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileChange {
    /// Repo-relative, `/`-separated; the new path of a rename.
    pub path: String,
    /// The old path of a rename.
    pub old_path: Option<String>,
    pub kind: ChangeKind,
    /// The file at the base; `None` when it was added.
    pub base: Option<FileText>,
    /// The file now; `None` when it was deleted.
    pub current: Option<FileText>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// A version of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileText {
    /// xxh64 of its bytes: tells versions apart without the text.
    pub hash: u64,
    /// Its text as dove's tools read it (no BOM, LF line endings); `None`
    /// when it is binary or larger than [`MAX_TEXT_BYTES`].
    pub text: Option<String>,
}

impl FileText {
    /// `bytes` as a version: their hash, and their text when they are text
    /// (UTF-8, no NUL) within [`MAX_TEXT_BYTES`].
    pub fn new(bytes: &[u8]) -> FileText {
        FileText::with_hash(xxhash_rust::xxh64::xxh64(bytes, 0), Some(bytes))
    }

    /// A version whose hash is already known; `bytes` is `None` when they
    /// weren't read (too large), which leaves the text out.
    pub fn with_hash(hash: u64, bytes: Option<&[u8]>) -> FileText {
        let text = bytes
            .filter(|bytes| bytes.len() <= MAX_TEXT_BYTES && !bytes.contains(&0))
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .map(|text| text.trim_start_matches('\u{feff}').replace("\r\n", "\n"));
        FileText { hash, text }
    }
}

/// One of a dove's live agents, as its teammates see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// Its name on its own dove's bus (`Flock`, `Worker1`); teammates
    /// address it as `@<handle>/<name>`.
    pub name: String,
    pub role: String,
    /// A session's lead (a root of the bus), not a worker.
    pub lead: bool,
    /// What it is doing: working, waiting, idle, …
    pub status: String,
    /// What it was asked to do.
    pub task: Option<String>,
    /// Its current step, e.g. "edit: src/api.rs".
    pub activity: Option<String>,
    /// Repo-relative files it changed.
    pub files: Vec<String>,
}

/// Mail between agents on different doves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mail {
    /// The message's id on the sending dove (a question is answered with
    /// `reply_to` set to it).
    pub id: i64,
    /// The sending agent's name on its own dove.
    pub from: String,
    /// The receiving agent's name on the receiving dove.
    pub to: String,
    pub kind: MailKind,
    pub body: String,
    /// What this replies to, as an id on the receiving dove: for an answer,
    /// the question the receiving dove sent.
    pub reply_to: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailKind {
    Message,
    Question,
    Answer,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_compare_across_url_forms() {
        let forms = [
            "git@github.com:doveide/dove.git",
            "https://github.com/doveide/dove",
            "https://user@GitHub.com/doveide/dove.git/",
            "ssh://git@github.com:22/doveide/dove.git",
        ];
        for form in forms {
            assert_eq!(normalize_remote(form), "github.com/doveide/dove", "{form}");
        }
    }

    #[test]
    fn same_repo_by_a_shared_remote_or_the_root_commit() {
        let ours = RepoIdentity { remotes: vec!["github.com/a/b".into(), "gitlab.com/a/b".into()], root: Some("r1".into()) };
        let by_remote = RepoIdentity { remotes: vec!["gitlab.com/a/b".into()], root: Some("other".into()) };
        let by_root = RepoIdentity { remotes: Vec::new(), root: Some("r1".into()) };
        let neither = RepoIdentity { remotes: vec!["github.com/c/d".into()], root: None };
        assert!(ours.same_repo(&by_remote) && ours.same_repo(&by_root) && !ours.same_repo(&neither));
    }

    #[test]
    fn file_text_reads_text_as_the_tools_do_and_skips_binary() {
        let text = FileText::new(b"a\r\nb\n");
        assert_eq!(text.text.as_deref(), Some("a\nb\n"));
        assert_ne!(text.hash, FileText::new(b"a\nb\n").hash, "the hash is of the bytes as they are");
        assert_eq!(FileText::new("\u{feff}a\r\n".as_bytes()).text.as_deref(), Some("a\n"));
        assert_eq!(FileText::new(b"\0\x01").text, None);
    }

    #[test]
    fn work_state_ordering_uses_seq_and_falls_back_to_timestamp() {
        let base = WorkState {
            repo: RepoIdentity::default(),
            branch: None,
            head: "h".into(),
            default_ref: None,
            base: None,
            ahead: 0,
            behind: 0,
            files: Vec::new(),
            truncated: false,
            at_ms: 1000,
            seq: 0,
        };
        let s1 = WorkState { seq: 1, at_ms: 1000, ..base.clone() };
        let s2_same_ms = WorkState { seq: 2, at_ms: 1000, ..base.clone() };
        let s2_clock_back = WorkState { seq: 2, at_ms: 900, ..base.clone() };
        assert!(s1.is_older_than(&s2_same_ms));
        assert!(!s2_same_ms.is_older_than(&s1));
        assert!(s1.is_older_than(&s2_clock_back));
        assert!(!s2_clock_back.is_older_than(&s1));

        // Legacy peers omitting `seq` deserialize with `seq == 0` and order by `at_ms`.
        let legacy_json = serde_json::json!({
            "repo": { "remotes": [], "root": null },
            "branch": null,
            "head": "h",
            "default_ref": null,
            "base": null,
            "ahead": 0,
            "behind": 0,
            "files": [],
            "truncated": false,
            "at_ms": 2000
        });
        let legacy: WorkState = serde_json::from_value(legacy_json).expect("legacy work state");
        assert_eq!(legacy.seq, 0);
        assert!(base.is_older_than(&legacy));
        assert!(!legacy.is_older_than(&base));
        assert!(!base.is_older_than(&base));
    }
}
