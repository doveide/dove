//! This dove's work in the shared repository as teammates get it: dove-git's
//! work state ([`workstate::collect`]) turned into the wire's [`WorkState`].

use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
#[cfg(test)]
use dove_agent::team::{state::DeltaOutcome, wire::TeamPayload};
use dove_agent::team::{
    state::Team,
    wire::{
        ChangeKind, FileChange, FileText, MAX_FILES, MAX_TEXT_BYTES, MAX_TOTAL_BYTES, RepoIdentity, WorkDelta, WorkResyncRequest,
        WorkState, normalize_remote,
    },
};
use dove_git::workstate::{self, Blob, Caps, ChangedFile, FileKind, WorkFiles};
#[cfg(test)]
use dove_share::PeerId;
use dove_share::Session;
use serde::Serialize;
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
        supports_delta: true,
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

/// `TeamPayload::WorkDelta(delta)` as JSON, without cloning the delta.
pub(crate) fn work_delta_value(delta: &WorkDelta) -> Value {
    #[derive(Serialize)]
    #[serde(tag = "t", rename_all = "snake_case")]
    enum DeltaPayload<'a> {
        WorkDelta(&'a WorkDelta),
    }
    serde_json::to_value(DeltaPayload::WorkDelta(delta)).unwrap_or(Value::Null)
}

/// `TeamPayload::WorkResync(req)` as JSON.
pub(crate) fn work_resync_value(req: &WorkResyncRequest) -> Value {
    #[derive(Serialize)]
    #[serde(tag = "t", rename_all = "snake_case")]
    enum ResyncPayload<'a> {
        WorkResync(&'a WorkResyncRequest),
    }
    serde_json::to_value(ResyncPayload::WorkResync(req)).unwrap_or(Value::Null)
}

/// Per-session state tracking the last broadcast [`WorkState`], cached raw
/// JSON bytes, sequence number, and peer delta capabilities so incremental
/// local edits emit compact [`WorkDelta`] frames only when every joined peer
/// understands them (falling back to full `Work` snapshots for legacy peers).
#[derive(Default)]
pub(crate) struct WorkPublisher {
    work_seq: u64,
    last_sent_work: Option<Arc<WorkState>>,
    last_sent_digest: Option<u64>,
    last_sent_json: Option<Arc<[u8]>>,
    peers: HashSet<String>,
    delta_peers: HashSet<String>,
}

/// What [`publish_checked`] sent over the session.
#[cfg(test)]
#[derive(Debug)]
pub(crate) enum PublishedWork {
    /// Nothing changed since the last broadcast; nothing was sent.
    Unchanged,
    /// Sent a full [`WorkState`] snapshot on a bulk stream.
    Snapshot(Arc<WorkState>),
    /// Sent a compact per-file [`WorkDelta`] on the ordered control stream.
    Delta { state: Arc<WorkState>, delta: WorkDelta },
}

impl WorkPublisher {
    /// Seed `work_seq` from wall-clock microseconds so a guest that crashes/restarts
    /// and rejoins within the 65 s reconnect window starts strictly ahead of its
    /// pre-restart sequence numbers rather than having updates dropped as stale.
    pub(crate) fn seeded() -> Self {
        let work_seq = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_micros() as u64);
        Self { work_seq, ..Self::default() }
    }

    pub(crate) fn peer_joined(&mut self, id: &str) {
        self.peers.insert(id.to_owned());
    }

    pub(crate) fn peer_left(&mut self, id: &str) {
        self.peers.remove(id);
        self.delta_peers.remove(id);
    }

    pub(crate) fn sync_peers<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        self.peers = ids.into_iter().map(str::to_owned).collect();
        self.delta_peers.retain(|id| self.peers.contains(id));
    }

    pub(crate) fn mark_delta_capable(&mut self, id: &str) {
        if self.peers.contains(id) {
            self.delta_peers.insert(id.to_owned());
        }
    }

    #[cfg(test)]
    pub(crate) fn has_delta_peer(&self, id: &str) -> bool {
        self.delta_peers.contains(id)
    }

    pub(crate) fn all_peers_support_delta(&self) -> bool {
        !self.peers.is_empty() && self.peers.iter().all(|id| self.delta_peers.contains(id))
    }

    pub(crate) fn cached_json(&self) -> Option<Arc<[u8]>> {
        self.last_sent_json.clone()
    }

    pub(crate) fn cache_json(&mut self, seq: u64, raw: Arc<[u8]>) {
        if self.last_sent_work.as_deref().is_some_and(|work| work.seq == seq) {
            self.last_sent_json = Some(raw);
        }
    }

    #[cfg(test)]
    pub(crate) fn seq(&self) -> u64 {
        self.work_seq
    }

    #[cfg(test)]
    pub(crate) fn last_sent(&self) -> Option<Arc<WorkState>> {
        self.last_sent_work.clone()
    }

    #[cfg(test)]
    pub(crate) fn work_seq_bump_for_test(&mut self, seq: u64) {
        self.work_seq = self.work_seq.max(seq);
    }

    #[cfg(test)]
    pub(crate) fn reset_for_test(&mut self, seq: u64, mut state: WorkState) {
        self.work_seq = seq;
        state.seq = seq;
        state.supports_delta = true;
        self.last_sent_digest = Some(work_digest(&state));
        self.last_sent_json = None;
        self.last_sent_work = Some(Arc::new(state));
    }
}

fn publish_inner(
    session: &Session,
    team: &Team,
    publisher: &Mutex<WorkPublisher>,
    mut state: WorkState,
) -> Option<(Arc<WorkState>, Option<WorkDelta>)> {
    let digest = work_digest(&state);
    let (arc, delta) = {
        let mut guard = publisher.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.last_sent_digest == Some(digest) && guard.last_sent_work.as_deref().is_some_and(|prev| same_work(prev, &state)) {
            return None;
        }
        guard.work_seq += 1;
        state.seq = guard.work_seq;
        state.supports_delta = true;
        let delta =
            if guard.all_peers_support_delta() { guard.last_sent_work.as_deref().and_then(|prev| state.diff_from(prev)) } else { None };
        let arc = Arc::new(state);
        guard.last_sent_work = Some(arc.clone());
        guard.last_sent_digest = Some(digest);
        guard.last_sent_json = None;
        (arc, delta)
    };
    team.set_mine((*arc).clone());
    match delta {
        Some(delta) if !delta.is_empty() => {
            session.send(None, work_delta_value(&delta));
            Some((arc, Some(delta)))
        }
        Some(_) => None,
        None => {
            if let Some(raw) = work_json(&arc) {
                publisher.lock().unwrap_or_else(PoisonError::into_inner).cache_json(arc.seq, raw.clone());
                session.send_bulk_raw(None, raw);
            }
            Some((arc, None))
        }
    }
}

/// Publish `state` for `team` over `session`: skips unchanged work, emits a
/// compact [`WorkDelta`] when every joined peer supports deltas, `repo`/`head`/
/// metadata match, and fewer files changed than a full snapshot, and otherwise
/// sends a full [`WorkState`] snapshot on a bulk stream.
pub(crate) fn publish(session: &Session, team: &Team, publisher: &Mutex<WorkPublisher>, state: WorkState) {
    let _ = publish_inner(session, team, publisher, state);
}

#[cfg(test)]
pub(crate) fn publish_checked(session: &Session, team: &Team, publisher: &Mutex<WorkPublisher>, state: WorkState) -> PublishedWork {
    match publish_inner(session, team, publisher, state) {
        None => PublishedWork::Unchanged,
        Some((state, None)) => PublishedWork::Snapshot(state),
        Some((state, Some(delta))) => PublishedWork::Delta { state, delta },
    }
}

/// Handle incoming work-sync payloads (`Work`, `WorkDelta`, `WorkResync`) for
/// an admitted teammate, updating `publisher`'s delta capability set; returns
/// `Some(payload)` for non-work payloads.
#[cfg(test)]
pub(crate) fn handle_work_payload(
    session: &Session,
    team: &Team,
    publisher: &Mutex<WorkPublisher>,
    from: &str,
    payload: TeamPayload,
) -> Option<TeamPayload> {
    match payload {
        TeamPayload::Work(work) => {
            if work.supports_delta {
                publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
            }
            team.set_work(from, work);
            None
        }
        TeamPayload::WorkDelta(delta) => {
            publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
            if let DeltaOutcome::Gap { expected_seq } = team.apply_work_delta(from, delta) {
                session.send(Some(&PeerId::from(from)), work_resync_value(&WorkResyncRequest { expected_seq }));
            }
            None
        }
        TeamPayload::WorkResync(_) => {
            publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
            if let Some(raw) = publisher.lock().unwrap_or_else(PoisonError::into_inner).cached_json() {
                session.send_bulk_raw(Some(&PeerId::from(from)), raw);
            } else if let Some(mine) = team.mine()
                && let Some(raw) = work_json(&mine)
            {
                publisher.lock().unwrap_or_else(PoisonError::into_inner).cache_json(mine.seq, raw.clone());
                session.send_bulk_raw(Some(&PeerId::from(from)), raw);
            }
            None
        }
        other => {
            if matches!(other, TeamPayload::IntentClaim(_) | TeamPayload::IntentRelease(_)) {
                publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
            }
            Some(other)
        }
    }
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

        let delta = WorkDelta {
            seq: 2,
            base_seq: 1,
            at_ms: 10,
            repo: RepoIdentity::default(),
            head: "h".into(),
            upserted: Vec::new(),
            removed: vec!["a".into()],
        };
        assert_eq!(serde_json::from_value::<TeamPayload>(work_delta_value(&delta)).unwrap(), TeamPayload::WorkDelta(delta));
        let resync = WorkResyncRequest { expected_seq: 1 };
        assert_eq!(serde_json::from_value::<TeamPayload>(work_resync_value(&resync)).unwrap(), TeamPayload::WorkResync(resync));
    }

    #[test]
    fn work_publisher_gates_deltas_on_peer_capability() {
        use dove_agent::team::state::registry;
        use dove_share::{Identity, Network, PeerInfo};

        let dir = std::env::temp_dir().join(format!("dove-work-cap-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let team = registry().open(&dir);
        let session = Session::host(
            &Identity::generate(),
            PeerInfo { id: PeerId::from(""), name: "Host".into(), version: "test".into() },
            Network::Local,
        )
        .expect("host");
        let publisher = Mutex::new(WorkPublisher::default());

        let state_with = |v: &str| {
            work_state(
                files(vec![
                    ChangedFile {
                        path: "a.rs".into(),
                        old_path: None,
                        kind: FileKind::Modified,
                        base: Some(blob(b"0\n")),
                        current: Some(blob(v.as_bytes())),
                    },
                    ChangedFile {
                        path: "b.rs".into(),
                        old_path: None,
                        kind: FileKind::Modified,
                        base: Some(blob(b"0\n")),
                        current: Some(blob(b"b\n")),
                    },
                    ChangedFile {
                        path: "c.rs".into(),
                        old_path: None,
                        kind: FileKind::Modified,
                        base: Some(blob(b"0\n")),
                        current: Some(blob(b"c\n")),
                    },
                ]),
                10,
            )
        };

        // Join a legacy peer that never advertises delta support.
        publisher.lock().unwrap().peer_joined("peer-legacy");
        assert!(
            matches!(publish_checked(&session, &team, &publisher, state_with("1\n")), PublishedWork::Snapshot(s) if s.seq == 1 && s.supports_delta)
        );
        // Even a 1-of-3 file edit emits a full Snapshot while a legacy peer is present!
        assert!(matches!(publish_checked(&session, &team, &publisher, state_with("2\n")), PublishedWork::Snapshot(s) if s.seq == 2));

        // Add a delta-capable peer while legacy peer is still present -> still full Snapshot.
        {
            let mut p = publisher.lock().unwrap();
            p.peer_joined("peer-new");
            p.mark_delta_capable("peer-new");
            assert!(!p.all_peers_support_delta());
        }
        assert!(matches!(publish_checked(&session, &team, &publisher, state_with("3\n")), PublishedWork::Snapshot(s) if s.seq == 3));

        // Once the legacy peer leaves, all remaining peers support deltas -> emits WorkDelta!
        publisher.lock().unwrap().peer_left("peer-legacy");
        assert!(publisher.lock().unwrap().all_peers_support_delta());
        assert!(matches!(
            publish_checked(&session, &team, &publisher, state_with("4\n")),
            PublishedWork::Delta { state, delta } if state.seq == 4 && delta.base_seq == 3 && delta.upserted.len() == 1
        ));

        session.end();
        registry().close(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
