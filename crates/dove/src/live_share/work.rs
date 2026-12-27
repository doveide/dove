//! This dove's work in the shared repository as teammates get it: dove-git's
//! work state ([`workstate::collect`]) turned into the wire's [`WorkState`].

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use dove_agent::team::wire::{
    ChangeKind, FileChange, FileText, MAX_FILES, MAX_TEXT_BYTES, MAX_TOTAL_BYTES, RepoIdentity, WorkState, normalize_remote,
};
use dove_git::workstate::{self, Blob, Caps, ChangedFile, FileKind, WorkFiles};
use serde::Serialize;
#[cfg(test)]
use serde_json::Value;

/// As much as one [`WorkState`] may carry.
const CAPS: Caps = Caps { max_files: MAX_FILES, max_file_bytes: MAX_TEXT_BYTES, max_total_bytes: MAX_TOTAL_BYTES };

/// The work state of the repository at `root`, now. Blocking (git): run it
/// on the background executor.
pub(crate) fn collect(root: &Path) -> Result<WorkState> {
    let at_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64);
    Ok(work_state(workstate::collect(root, &CAPS)?, at_ms))
}

/// `files` as the wire carries it.
pub(crate) fn work_state(files: WorkFiles, at_ms: u64) -> WorkState {
    let mut remotes: Vec<String> = Vec::with_capacity(files.remotes.len());
    for remote in files.remotes.iter().map(|url| normalize_remote(url)) {
        if !remotes.contains(&remote) {
            remotes.push(remote);
        }
    }
    WorkState {
        repo: RepoIdentity { remotes, root: files.root_commit },
        branch: files.branch,
        head: files.head,
        default_ref: files.default_ref,
        base: files.base,
        ahead: files.ahead,
        behind: files.behind,
        files: files.files.into_iter().map(file_change).collect(),
        truncated: files.truncated,
        at_ms,
        seq: 0,
    }
}

fn file_change(file: ChangedFile) -> FileChange {
    FileChange {
        path: file.path,
        old_path: file.old_path,
        kind: match file.kind {
            FileKind::Added => ChangeKind::Added,
            FileKind::Modified => ChangeKind::Modified,
            FileKind::Deleted => ChangeKind::Deleted,
            FileKind::Renamed => ChangeKind::Renamed,
        },
        base: file.base.map(file_text),
        current: file.current.map(file_text),
    }
}

/// A version as the wire has it: the wire's one text rule
/// ([`FileText::with_hash`]), so teammates' texts and the guard's previews
/// agree.
fn file_text(blob: Blob) -> FileText {
    FileText::with_hash(blob.hash, blob.bytes.as_deref())
}

/// Whether two work states say the same, whenever they were collected.
pub(crate) fn same_work(a: &WorkState, b: &WorkState) -> bool {
    a.repo == b.repo
        && a.branch == b.branch
        && a.head == b.head
        && a.default_ref == b.default_ref
        && a.base == b.base
        && a.ahead == b.ahead
        && a.behind == b.behind
        && a.truncated == b.truncated
        && a.files == b.files
}

/// Fast content digest of `state` (excluding `at_ms`), using each file's
/// precomputed xxh64 hashes instead of rescanning megabytes of text.
pub(crate) fn work_digest(state: &WorkState) -> u64 {
    let mut hasher = DefaultHasher::new();
    state.repo.remotes.hash(&mut hasher);
    state.repo.root.hash(&mut hasher);
    state.branch.hash(&mut hasher);
    state.head.hash(&mut hasher);
    state.default_ref.hash(&mut hasher);
    state.base.hash(&mut hasher);
    state.ahead.hash(&mut hasher);
    state.behind.hash(&mut hasher);
    state.truncated.hash(&mut hasher);
    state.files.len().hash(&mut hasher);
    for file in &state.files {
        file.path.hash(&mut hasher);
        file.old_path.hash(&mut hasher);
        std::mem::discriminant(&file.kind).hash(&mut hasher);
        file.base.as_ref().map(|f| (f.hash, f.text.is_some())).hash(&mut hasher);
        file.current.as_ref().map(|f| (f.hash, f.text.is_some())).hash(&mut hasher);
    }
    hasher.finish()
}

/// The wire's `TeamPayload::Work`, borrowing `state`.
#[derive(Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Payload<'a> {
    Work(&'a WorkState),
}

/// `TeamPayload::Work(state)` serialized directly to JSON bytes, avoiding an
/// intermediate `serde_json::Value` DOM allocation and cheap to share across
/// broadcasts and resends via `Arc<[u8]>`.
pub(crate) fn work_json(state: &WorkState) -> Option<Arc<[u8]>> {
    match serde_json::to_vec(&Payload::Work(state)) {
        Ok(bytes) => Some(bytes.into()),
        Err(err) => {
            log::warn!("live share: can't encode work state: {err}");
            None
        }
    }
}

/// `TeamPayload::Work(state)` as JSON, without copying the state into a
/// payload first.
#[cfg(test)]
pub(crate) fn work_value(state: &WorkState) -> Value {
    serde_json::to_value(Payload::Work(state)).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use dove_agent::team::wire::TeamPayload;

    use super::*;

    fn blob(bytes: &[u8]) -> Blob {
        Blob { hash: xxh(bytes), bytes: Some(bytes.to_vec()) }
    }

    fn xxh(bytes: &[u8]) -> u64 {
        FileText::new(bytes).hash
    }

    fn files(changed: Vec<ChangedFile>) -> WorkFiles {
        WorkFiles {
            branch: Some("feat/csv".into()),
            head: "c0ffee".into(),
            default_ref: Some("origin/main".into()),
            base: Some("ba5e".into()),
            ahead: 3,
            behind: 1,
            remotes: vec![
                "git@github.com:doveide/dove.git".into(),
                "https://github.com/doveide/dove".into(),
                "https://gitlab.com/mirror/dove.git".into(),
            ],
            root_commit: Some("r00t".into()),
            files: changed,
            truncated: false,
        }
    }

    #[test]
    fn converts_the_branch_the_repository_and_each_file() {
        let state = work_state(
            files(vec![
                ChangedFile {
                    path: "src/api.rs".into(),
                    old_path: None,
                    kind: FileKind::Modified,
                    base: Some(blob(b"fn a() {}\r\nfn b() {}\r\n")),
                    current: Some(blob(b"fn a() {}\r\nfn c() {}\r\n")),
                },
                ChangedFile {
                    path: "new.md".into(),
                    old_path: Some("old.md".into()),
                    kind: FileKind::Renamed,
                    base: Some(blob(b"# Notes\n")),
                    current: Some(blob(b"# Notes\n")),
                },
                ChangedFile { path: "gone.txt".into(), old_path: None, kind: FileKind::Deleted, base: Some(blob(b"x")), current: None },
            ]),
            42,
        );
        assert_eq!(state.branch.as_deref(), Some("feat/csv"));
        assert_eq!((state.head.as_str(), state.base.as_deref(), state.ahead, state.behind), ("c0ffee", Some("ba5e"), 3, 1));
        assert_eq!(state.at_ms, 42);
        // Two spellings of one remote are one.
        assert_eq!(state.repo.remotes, ["github.com/doveide/dove", "gitlab.com/mirror/dove"]);
        assert_eq!(state.repo.root.as_deref(), Some("r00t"));

        let api = state.file("src/api.rs").unwrap();
        assert_eq!(api.kind, ChangeKind::Modified);
        // CRLF becomes LF; the hash stays the bytes'.
        assert_eq!(api.base.as_ref().unwrap().text.as_deref(), Some("fn a() {}\nfn b() {}\n"));
        assert_eq!(api.current.as_ref().unwrap().text.as_deref(), Some("fn a() {}\nfn c() {}\n"));
        assert_eq!(api.current.as_ref().unwrap().hash, xxh(b"fn a() {}\r\nfn c() {}\r\n"));

        let renamed = state.file("old.md").unwrap();
        assert_eq!((renamed.path.as_str(), renamed.kind), ("new.md", ChangeKind::Renamed));
        let gone = state.file("gone.txt").unwrap();
        assert_eq!((gone.kind, gone.current.is_none()), (ChangeKind::Deleted, true));
    }

    #[test]
    fn binary_invalid_and_oversize_versions_keep_only_their_hash() {
        let binary = b"PNG\0\x01\x02";
        let latin1 = b"caf\xe9";
        let state = work_state(
            files(vec![
                ChangedFile { path: "logo.png".into(), old_path: None, kind: FileKind::Added, base: None, current: Some(blob(binary)) },
                ChangedFile { path: "latin1.txt".into(), old_path: None, kind: FileKind::Added, base: None, current: Some(blob(latin1)) },
                // Over the caps, dove-git sent the hash alone.
                ChangedFile {
                    path: "big.json".into(),
                    old_path: None,
                    kind: FileKind::Modified,
                    base: Some(Blob { hash: 7, bytes: None }),
                    current: Some(Blob { hash: 8, bytes: None }),
                },
            ]),
            0,
        );
        let current = |path: &str| state.file(path).unwrap().current.clone().unwrap();
        assert_eq!(current("logo.png"), FileText { hash: xxh(binary), text: None });
        assert_eq!(current("latin1.txt"), FileText { hash: xxh(latin1), text: None });
        assert_eq!(current("big.json"), FileText { hash: 8, text: None });
        assert_eq!(state.file("big.json").unwrap().base, Some(FileText { hash: 7, text: None }));
        // Matches the wire's own idea of a version.
        assert_eq!(current("logo.png"), FileText::new(binary));
    }

    #[test]
    fn a_byte_order_mark_isnt_part_of_the_text() {
        let bom = "\u{feff}fn a() {}\r\n".as_bytes();
        let state = work_state(
            files(vec![ChangedFile { path: "bom.rs".into(), old_path: None, kind: FileKind::Added, base: None, current: Some(blob(bom)) }]),
            0,
        );
        let current = state.file("bom.rs").unwrap().current.clone().unwrap();
        assert_eq!(current, FileText { hash: xxh(bom), text: Some("fn a() {}\n".into()) });
    }

    #[test]
    fn the_same_work_whenever_it_was_collected() {
        let change = || ChangedFile { path: "a".into(), old_path: None, kind: FileKind::Added, base: None, current: Some(blob(b"1\n")) };
        let first = work_state(files(vec![change()]), 1);
        let mut later = work_state(files(vec![change()]), 2);
        later.seq = 7;
        assert!(same_work(&first, &later));
        let mut edited = later.clone();
        edited.files[0].current = Some(FileText::new(b"2\n"));
        assert!(!same_work(&first, &edited));
        let mut moved = later;
        moved.ahead += 1;
        assert!(!same_work(&first, &moved));
    }

    #[test]
    fn work_value_and_work_json_match_the_wires_work_payload() {
        let state = work_state(
            files(vec![ChangedFile { path: "a".into(), old_path: None, kind: FileKind::Added, base: None, current: Some(blob(b"1\n")) }]),
            9,
        );
        let payload: TeamPayload = serde_json::from_value(work_value(&state)).unwrap();
        assert_eq!(payload, TeamPayload::Work(state.clone()));
        assert_eq!(work_value(&state), serde_json::to_value(TeamPayload::Work(state.clone())).unwrap());
        let raw = work_json(&state).unwrap();
        let decoded: TeamPayload = serde_json::from_slice(&raw).unwrap();
        assert_eq!(decoded, TeamPayload::Work(state.clone()));

        // Digest ignores `at_ms` and changes on content/metadata changes.
        let mut later = state.clone();
        later.at_ms = 999;
        assert_eq!(work_digest(&state), work_digest(&later));
        let mut edited = later;
        edited.files[0].current = Some(FileText::new(b"2\n"));
        assert_ne!(work_digest(&state), work_digest(&edited));
    }
}
