//! `agent_dir/dove.db`: sessions, their entry trees and a full-text index.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, anyhow, bail};
use dove_agent_model::ChosenBy;
use dove_llm::{AssistantMessage, Content, Message, UserMessage};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use uuid::Uuid;

use super::{Entry, EntryBody, EntryId, SessionContext, SessionId, build_context};

/// `PRAGMA user_version` of [`SCHEMA`]. It goes up only for a change an
/// older dove can't read (they refuse a newer version). Additions that
/// older builds simply ignore, such as Flock flows' `session_flows` and
/// `flow_runs`, are created in place on open and keep the version, so
/// going back to an older build keeps every chat.
const SCHEMA_VERSION: i64 = 1;
/// Bound on a parent walk, so a corrupt cycle cannot loop forever.
const MAX_BRANCH_HOPS: i64 = 10_000_000;
const SESSION_COLUMNS: &str = "s.id, s.cwd, s.title, s.title_auto, s.created_at, s.updated_at, s.leaf_entry_id, s.parent_session_id";

/// The Flock bus's tables in the same file (`subagent::bus`), keyed by
/// `session_id`: a deleted session's run goes with it.
const RUN_TABLES: [&str; 5] = ["message_recipients", "messages", "flock_tasks", "flock_agents", "flock_entries"];

/// The database schema. WAL mode; versioned with `PRAGMA user_version`.
/// Timestamps are Unix milliseconds. `sessions.leaf_entry_id` is the
/// persisted leaf (`NULL`: before the first entry); `entries_fts` holds the
/// text of user and assistant messages for history search;
/// `session_flows` is the Flock flow a chat runs, as it ran (a resumed chat,
/// or a run, never changes under an edit of the flow); `flow_runs` each run
/// of it, with the last state of every node for the live view;
/// `usage_asides` the paid replies that are no message of a conversation
/// (a retried attempt, a reply a guard dropped, compaction notes: of
/// `session_id`; the app's one-shot AI actions: of none, named by
/// `label`), so Settings › Spending counts them; `session_modes` the
/// approval mode a chat runs on (its task's Ask or Always allow), so it
/// goes on with it when reopened; `session_grants` what its task allowed
/// "for this task only" (a tool, or the internet), so a reopened chat
/// doesn't ask again.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id                TEXT PRIMARY KEY,
    cwd               TEXT NOT NULL,
    title             TEXT,
    title_auto        INTEGER NOT NULL DEFAULT 1,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    leaf_entry_id     TEXT,
    parent_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL
);
CREATE INDEX IF NOT EXISTS sessions_cwd_updated ON sessions(cwd, updated_at DESC);

CREATE TABLE IF NOT EXISTS entries (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    parent_id  TEXT,
    seq        INTEGER NOT NULL,
    kind       TEXT NOT NULL,
    body       TEXT NOT NULL CHECK (json_valid(body)),
    created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS entries_session_seq ON entries(session_id, seq);
CREATE INDEX IF NOT EXISTS entries_parent ON entries(parent_id);

CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
    text,
    session_id UNINDEXED,
    entry_id UNINDEXED
);

CREATE TABLE IF NOT EXISTS session_flows (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    flow_id    TEXT NOT NULL,
    rev        INTEGER NOT NULL,
    chosen_by  TEXT NOT NULL,
    flow       TEXT NOT NULL CHECK (json_valid(flow))
);

CREATE TABLE IF NOT EXISTS flow_runs (
    run_id      TEXT PRIMARY KEY,
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    trigger     TEXT NOT NULL,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    outcome     TEXT,
    cost_usd    REAL NOT NULL DEFAULT 0,
    nodes       TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS flow_runs_session ON flow_runs(session_id, started_at);

-- The project as a built-in run began, its change is measured from (a git
-- tree id and its big untracked files, as JSON); a resume takes it up.
CREATE TABLE IF NOT EXISTS flow_run_bases (
    run_id TEXT PRIMARY KEY REFERENCES flow_runs(run_id) ON DELETE CASCADE,
    tree   TEXT NOT NULL
);

-- How many files a built-in run changed, measured from its base.
CREATE TABLE IF NOT EXISTS flow_run_changes (
    run_id TEXT PRIMARY KEY REFERENCES flow_runs(run_id) ON DELETE CASCADE,
    files  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS usage_asides (
    session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    label      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    body       TEXT NOT NULL CHECK (json_valid(body))
);

CREATE TABLE IF NOT EXISTS session_modes (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    mode       TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS session_grants (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    tool       TEXT NOT NULL,
    PRIMARY KEY (session_id, tool)
);

CREATE TABLE IF NOT EXISTS session_side_threads (
    session_id      TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    root_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
    forked_messages INTEGER NOT NULL DEFAULT 0,
    forked_entry_id TEXT,
    read_only       INTEGER NOT NULL DEFAULT 0,
    promoted_at     INTEGER
);
CREATE INDEX IF NOT EXISTS session_side_threads_root ON session_side_threads(root_session_id);

CREATE TABLE IF NOT EXISTS memories (
    id                TEXT PRIMARY KEY,
    project_key       TEXT NOT NULL,
    scope             TEXT NOT NULL,
    category          TEXT NOT NULL,
    title             TEXT NOT NULL,
    body              TEXT NOT NULL,
    veracity          TEXT NOT NULL,
    confidence        REAL NOT NULL DEFAULT 1.0,
    source_session_id TEXT,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    superseded_by     TEXT
);
CREATE INDEX IF NOT EXISTS memories_project_updated ON memories(project_key, updated_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
    title,
    body,
    category,
    memory_id UNINDEXED,
    project_key UNINDEXED
);

CREATE TABLE IF NOT EXISTS memory_anchors (
    memory_id    TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
    rel_path     TEXT NOT NULL,
    symbol_hint  TEXT,
    git_blob_sha TEXT NOT NULL,
    PRIMARY KEY (memory_id, rel_path, git_blob_sha)
);
CREATE INDEX IF NOT EXISTS memory_anchors_path ON memory_anchors(rel_path);

CREATE TABLE IF NOT EXISTS consolidation_jobs (
    id          TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    status      TEXT NOT NULL,
    lease_until INTEGER NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    cost_usd    REAL NOT NULL DEFAULT 0.0,
    error       TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS consolidation_jobs_session ON consolidation_jobs(session_id);

CREATE TABLE IF NOT EXISTS consolidation_spend (
    day       TEXT PRIMARY KEY,
    spent_usd REAL NOT NULL DEFAULT 0.0
);

CREATE TABLE IF NOT EXISTS session_imports (
    session_id        TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    source            TEXT NOT NULL,
    source_id         TEXT NOT NULL,
    source_path       TEXT,
    source_updated_at INTEGER NOT NULL DEFAULT 0,
    imported_at       INTEGER NOT NULL,
    fingerprint       TEXT NOT NULL,
    imported_seq_max  INTEGER NOT NULL DEFAULT -1
);
CREATE UNIQUE INDEX IF NOT EXISTS session_imports_source_key ON session_imports(source, source_id);
";

/// A `sessions` row.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    pub id: SessionId,
    pub cwd: PathBuf,
    pub title: Option<String>,
    /// The title was generated, not set by the user.
    pub title_auto: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub leaf: Option<EntryId>,
    /// The session this one was forked from.
    pub parent_session: Option<SessionId>,
}

/// A `/btw` side-thread record in `session_side_threads`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideThreadRecord {
    pub session_id: SessionId,
    /// Root main task session id (1-hop anchor even for nested `/btw`).
    pub root_session_id: Option<SessionId>,
    /// Visible user/assistant message count inherited at fork time.
    pub forked_messages: usize,
    /// Last copied entry id in this forked session (`None` if source was empty).
    pub forked_entry_id: Option<EntryId>,
    /// Unix ms when promoted; `None` while still a side thread.
    pub promoted_at: Option<i64>,
}

impl SideThreadRecord {
    /// True while this `/btw` side thread has not been promoted into a
    /// standalone task.
    pub fn is_unpromoted(&self) -> bool {
        self.promoted_at.is_none()
    }
}

/// A full-text match.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub session: SessionInfo,
    pub entry_id: EntryId,
    /// The matching text around the hit.
    pub snippet: String,
}

/// A session as a chat history lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatSummary {
    pub session: SessionInfo,
    /// User and assistant messages with text (what the chat shows as
    /// messages; tool steps don't count).
    pub messages: u64,
    /// The model of the latest answer, `provider/id`.
    pub model: Option<String>,
    /// The first prompt's text, for a chat with no title.
    pub first_prompt: Option<String>,
    /// External tool this chat was imported from (`pi`, `claude`, `codex`,
    /// `opencode`), or `None` for a native Dove session.
    pub source: Option<String>,
}

/// Stored provenance of an imported session (`session_imports`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRecord {
    pub session_id: SessionId,
    pub source: String,
    pub source_id: String,
    pub source_path: Option<PathBuf>,
    pub source_updated_at: i64,
    pub imported_at: i64,
    pub fingerprint: String,
    /// Highest `entries.seq` written by the importer (`-1` when none or when
    /// restored as a native Dove session whose usage counts normally).
    pub imported_seq_max: i64,
    /// Highest `entries.seq` currently in the session; greater than
    /// `imported_seq_max` when the user has already continued the chat in Dove.
    pub current_seq_max: i64,
}

impl ImportRecord {
    /// True when the user has appended new turns in Dove after the import.
    pub fn has_local_continuation(&self) -> bool {
        self.imported_seq_max >= 0 && self.current_seq_max > self.imported_seq_max
    }
}

/// One entry supplied to [`SessionStore::import_session`].
#[derive(Clone, Debug, PartialEq)]
pub struct ImportedEntry {
    /// Source-local entry id used to wire `parent_id` and body references
    /// (`Compaction`, `BranchSummary`, `Label`); remapped to a fresh UUID v7
    /// on insert so imported rows never collide across sessions.
    pub id: String,
    pub parent_id: Option<String>,
    /// Unix milliseconds.
    pub created_at: i64,
    pub body: EntryBody,
}

/// Everything [`SessionStore::import_session`] needs to persist one imported
/// or restored session atomically.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportSessionSpec {
    /// Stable source tag (`pi`, `claude`, `codex`, `opencode`, `dove`).
    pub source: String,
    /// Stable identifier within `source` (used for deduplication).
    pub source_id: String,
    /// Original file or database path on disk, when known.
    pub source_path: Option<PathBuf>,
    /// Working directory the session belongs to.
    pub cwd: PathBuf,
    pub title: Option<String>,
    pub title_auto: bool,
    pub created_at: i64,
    pub updated_at: i64,
    /// Stable content hash used to detect whether the source changed since last import.
    pub fingerprint: String,
    /// Entries in topological append order (parents before children).
    pub entries: Vec<ImportedEntry>,
    /// Source-local id of the active leaf; defaults to the last entry when `None`.
    pub leaf_id: Option<String>,
    /// Optional saved approval mode (e.g. from a Dove backup).
    pub approval_mode: Option<String>,
    /// When `true`, imported entries are excluded from Dove's spending/budget
    /// totals while any later turns appended in Dove still count.
    pub exclude_imported_usage: bool,
    /// When restoring a native Dove backup, preserve its original `session.id`
    /// if it does not already exist in this store.
    pub preferred_session_id: Option<String>,
}

/// How [`SessionStore::import_session`] handles an already-imported `(source, source_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportMode {
    /// Skip any `(source, source_id)` already present in `session_imports`.
    SkipExisting,
    /// Re-sync when `fingerprint` changed and the session has not been continued
    /// locally in Dove; skip unchanged or locally diverged sessions.
    UpdateIfChanged,
    /// Always import as a new standalone session (disassociates provenance
    /// key by giving it a unique suffixed `source_id`).
    ImportCopy,
}

/// Outcome of [`SessionStore::import_session`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportOutcome {
    Imported { session_id: SessionId },
    Updated { session_id: SessionId },
    Skipped { session_id: SessionId },
    Diverged { session_id: SessionId },
}

/// One assistant message's usage, for spending ([`SessionStore::usage_since`]).
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRecord {
    pub at_ms: i64,
    /// The task's session id (a subagent's parent's).
    pub task: String,
    pub title: Option<String>,
    pub cwd: String,
    /// The flow the task ran: its id and name.
    pub flow: Option<(String, String)>,
    pub provider: String,
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// In USD, as the provider's price list priced it when it was sent.
    pub cost: f64,
    /// The task's first prompt's text, for a task with no title.
    pub first_prompt: Option<String>,
}

/// A session's saved run ([`SessionStore::last_flow_run`]).
#[derive(Clone, Debug, PartialEq)]
pub struct SavedRun {
    pub run: String,
    /// Its nodes' last states, a JSON object by node path.
    pub nodes: String,
    /// How it ended (`success`, `failure: …`, `stopped`), and how long it
    /// ran (ms) and cost; no outcome while it never finished.
    pub outcome: Option<String>,
    pub duration_ms: u64,
    pub cost_usd: f64,
    /// When it began (ms since the epoch).
    pub started_at: i64,
    /// The project its change is measured from (the built-in flow's),
    /// as `subagent::policy::Base` writes it.
    pub base: Option<String>,
    /// How many files it changed, from its base (the built-in flow's).
    pub files: Option<usize>,
}

/// The session database. `Send + Sync`: one store is shared by the UI,
/// every session and its subagents.
pub struct SessionStore {
    db: Mutex<Connection>,
    /// The database's file, for [`Self::scan_db`]; `None` in memory.
    path: Option<PathBuf>,
}

/// The connection a whole-table read runs on ([`SessionStore::scan_db`]).
enum ScanDb<'a> {
    Own(Connection),
    Shared(MutexGuard<'a, Connection>),
}

impl std::ops::Deref for ScanDb<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Self::Own(db) => db,
            Self::Shared(db) => db,
        }
    }
}

impl SessionStore {
    /// Open (creating and migrating) `agent_dir/dove.db`.
    pub fn open(agent_dir: &Path) -> anyhow::Result<Self> {
        dove_os::paths::ensure_private_dir(agent_dir).with_context(|| format!("creating {}", agent_dir.display()))?;
        let path = agent_dir.join("dove.db");
        let db = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
        let _ = dove_os::paths::set_owner_only(&path);
        let store = Self::init(db).with_context(|| format!("initialising {}", path.display()))?;
        Ok(Self { path: Some(path), ..store })
    }

    /// The folder of the database's file; `None` in memory.
    pub(crate) fn agent_dir(&self) -> Option<&Path> {
        self.path.as_deref()?.parent()
    }

    fn init(mut db: Connection) -> anyhow::Result<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        // Every transaction here reads, then writes. A deferred one takes the write lock only at
        // its first write, and when another connection to the file holds that lock or wrote since
        // the read began, SQLite fails it at once (SQLITE_BUSY, SQLITE_BUSY_SNAPSHOT) without the
        // busy timeout. Taking the lock at BEGIN makes such a write wait for the other instead.
        db.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
        db.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!("dove.db has schema version {version}, newer than this build's {SCHEMA_VERSION}");
        }
        db.execute_batch(SCHEMA)?;
        db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Self { db: Mutex::new(db), path: None })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        // Every write is one statement or one transaction, so a panic in
        // another holder leaves the database consistent.
        self.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A read-only connection of its own for a read that goes through whole
    /// tables: many seconds on a database of gigabytes, which the Agents
    /// board and every running agent would wait out on the shared one. WAL
    /// lets it read while the shared one writes. A database in memory has
    /// only the shared one.
    fn scan_db(&self) -> anyhow::Result<ScanDb<'_>> {
        let Some(path) = &self.path else { return Ok(ScanDb::Shared(self.db())) };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags).with_context(|| format!("opening {} to read", path.display()))?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(ScanDb::Own(db))
    }

    /// The connection, for the Flock bus's tables in the same file: one
    /// connection, so their writes never race this store's transactions.
    pub(crate) fn connection(&self) -> MutexGuard<'_, Connection> {
        self.db()
    }

    /// A new, empty session in `cwd`.
    pub fn create(&self, cwd: &Path) -> anyhow::Result<SessionInfo> {
        let id = Uuid::now_v7().to_string();
        let db = self.db();
        db.execute("INSERT INTO sessions (id, cwd, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)", params![id, cwd_key(cwd), now_ms()])?;
        session_info(&db, &id)
    }

    /// The session `id`, or the one session whose id starts with it.
    pub fn open_session(&self, id: &str) -> anyhow::Result<SessionInfo> {
        let db = self.db();
        if let Some(info) = find_session(&db, id)? {
            return Ok(info);
        }
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            bail!("no session {id}");
        }
        let mut statement = db.prepare(&format!("SELECT {SESSION_COLUMNS} FROM sessions s WHERE s.id LIKE ?1 || '%' LIMIT 2"))?;
        let mut matches = statement.query_map([id.to_ascii_lowercase()], session_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        match matches.len() {
            0 => bail!("no session {id}"),
            1 => Ok(matches.remove(0)),
            _ => bail!("session id prefix {id} is ambiguous"),
        }
    }

    /// Append `entry` under the leaf and make it the leaf.
    pub fn append(&self, session: &str, entry: EntryBody) -> anyhow::Result<EntryId> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let leaf: Option<String> = tx
            .query_row("SELECT leaf_entry_id FROM sessions WHERE id = ?1", [session], |row| row.get(0))
            .optional()?
            .ok_or_else(|| anyhow!("no session {session}"))?;
        let seq: i64 = tx.query_row("SELECT COALESCE(MAX(seq) + 1, 0) FROM entries WHERE session_id = ?1", [session], |row| row.get(0))?;
        let id = Uuid::now_v7().to_string();
        let now = now_ms();
        insert_entry(&tx, session, &id, leaf.as_deref(), seq, &entry, now)?;
        tx.execute("UPDATE sessions SET leaf_entry_id = ?2, updated_at = ?3 WHERE id = ?1", params![session, id, now])?;
        tx.commit()?;
        Ok(id.into())
    }

    /// Put `body` in place of entry `id`'s, where it stands in the tree: a
    /// message whose images were made smaller to fit a provider's limit.
    pub fn replace_body(&self, session: &str, id: &str, body: &EntryBody) -> anyhow::Result<()> {
        let json = serde_json::to_value(body)?;
        let changed =
            self.db().execute("UPDATE entries SET body = ?3 WHERE id = ?1 AND session_id = ?2", params![id, session, json.to_string()])?;
        if changed == 0 {
            bail!("entry {id} is not in session {session}");
        }
        Ok(())
    }

    pub fn leaf(&self, session: &str) -> anyhow::Result<Option<EntryId>> {
        Ok(session_info(&self.db(), session)?.leaf)
    }

    /// Move the leaf (branch, rewind); `None` is before the first entry.
    pub fn set_leaf(&self, session: &str, leaf: Option<&str>) -> anyhow::Result<()> {
        let db = self.db();
        session_info(&db, session)?;
        if let Some(leaf) = leaf {
            let owned = db.query_row("SELECT 1 FROM entries WHERE id = ?1 AND session_id = ?2", [leaf, session], |_| Ok(())).optional()?;
            if owned.is_none() {
                bail!("entry {leaf} is not in session {session}");
            }
        }
        db.execute("UPDATE sessions SET leaf_entry_id = ?2, updated_at = ?3 WHERE id = ?1", params![session, leaf, now_ms()])?;
        Ok(())
    }

    /// The active branch, root to leaf.
    pub fn branch(&self, session: &str) -> anyhow::Result<Vec<Entry>> {
        let db = self.db();
        match session_info(&db, session)?.leaf {
            Some(leaf) => path_to(&db, session, &leaf),
            None => Ok(Vec::new()),
        }
    }

    /// What a request sends of the active branch ([`build_context`]). Every
    /// step of a turn asks for it, so only the entries it is made of are
    /// read: a compacted chat sends the last of thousands.
    pub fn context(&self, session: &str) -> anyhow::Result<SessionContext> {
        let db = self.db();
        let Some(leaf) = session_info(&db, session)?.leaf else { return Ok(SessionContext::default()) };
        Ok(build_context(&context_entries(&db, session, &links_to(&db, session, &leaf)?)?))
    }

    /// The user messages on the active branch, oldest first, with their text
    /// (`Command::Rewind`'s `user_index` indexes this).
    pub fn user_messages_on_branch(&self, session: &str) -> anyhow::Result<Vec<(EntryId, String)>> {
        Ok(self
            .branch(session)?
            .into_iter()
            .filter_map(|entry| match &entry.body {
                EntryBody::Message { message: Message::User(user) } => Some((entry.id.clone(), joined_text(&user.content))),
                _ => None,
            })
            .collect())
    }

    /// A new session holding a copy of the root → `at` path (with new entry
    /// ids), whose parent is `session`.
    pub fn fork(&self, session: &str, at: &str) -> anyhow::Result<SessionInfo> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let source = session_info(&tx, session)?;
        let path = path_to(&tx, session, at)?;
        let Some(last) = path.last() else {
            bail!("entry {at} is not in session {session}");
        };
        let id = Uuid::now_v7().to_string();
        let now = now_ms();
        tx.execute(
            "INSERT INTO sessions (id, cwd, title, title_auto, created_at, updated_at, parent_session_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
            params![id, cwd_key(&source.cwd), source.title, source.title_auto, now, session],
        )?;
        let mut renamed: HashMap<EntryId, EntryId> = HashMap::with_capacity(path.len());
        for (seq, entry) in path.iter().enumerate() {
            let copy: EntryId = Uuid::now_v7().to_string().into();
            let parent = entry.parent_id.as_ref().and_then(|parent| renamed.get(parent)).map(|parent| &**parent);
            let body = renamed_body(&entry.body, &renamed);
            insert_entry(&tx, &id, &copy, parent, seq as i64, &body, entry.created_at)?;
            renamed.insert(entry.id.clone(), copy);
        }
        tx.execute("UPDATE sessions SET leaf_entry_id = ?2 WHERE id = ?1", params![id, &*renamed[&last.id]])?;
        // The fork runs the flow its source ran, on the mode it ran on.
        tx.execute(
            "INSERT INTO session_flows (session_id, flow_id, rev, chosen_by, flow)
             SELECT ?2, flow_id, rev, chosen_by, flow FROM session_flows WHERE session_id = ?1",
            params![session, id],
        )?;
        tx.execute(
            "INSERT INTO session_modes (session_id, mode) SELECT ?2, mode FROM session_modes WHERE session_id = ?1",
            params![session, id],
        )?;
        let info = session_info(&tx, &id)?;
        tx.commit()?;
        Ok(info)
    }

    /// Fork `session` at its current leaf into a `/btw` side thread with the
    /// same flow, approval mode, and per-session grants as `session`.
    ///
    /// Anchors `root_session_id` (and `parent_session_id`) to the root main
    /// task in 1 hop—so running `/btw` inside an unpromoted `/btw` thread
    /// copies the inner thread's context while staying a sibling under the main
    /// task. A promoted side thread is a standalone root task, so `/btw` inside
    /// it anchors to the promoted task itself.
    pub fn fork_side_thread(&self, session: &str) -> anyhow::Result<(SessionInfo, SideThreadRecord)> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let source = session_info(&tx, session)?;
        let root_id: String = tx
            .query_row("SELECT root_session_id FROM session_side_threads WHERE session_id = ?1 AND promoted_at IS NULL", [session], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten()
            .unwrap_or_else(|| source.id.to_string());
        let id = Uuid::now_v7().to_string();
        let now = now_ms();
        // Start untitled so the side thread titles itself from the `/btw` prompt.
        tx.execute(
            "INSERT INTO sessions (id, cwd, title, title_auto, created_at, updated_at, parent_session_id)
             VALUES (?1, ?2, NULL, 1, ?3, ?3, ?4)",
            params![id, cwd_key(&source.cwd), now, root_id],
        )?;
        let mut forked_messages = 0usize;
        let mut forked_entry_id: Option<EntryId> = None;
        if let Some(leaf) = &source.leaf {
            let path = path_to(&tx, session, leaf)?;
            if let Some(last) = path.last() {
                let mut renamed: HashMap<EntryId, EntryId> = HashMap::with_capacity(path.len());
                for (seq, entry) in path.iter().enumerate() {
                    if is_visible_chat_entry(&entry.body) {
                        forked_messages += 1;
                    }
                    let copy: EntryId = Uuid::now_v7().to_string().into();
                    let parent = entry.parent_id.as_ref().and_then(|parent| renamed.get(parent)).map(|parent| &**parent);
                    let body = renamed_body(&entry.body, &renamed);
                    insert_entry(&tx, &id, &copy, parent, seq as i64, &body, entry.created_at)?;
                    renamed.insert(entry.id.clone(), copy);
                }
                let copied_leaf = renamed[&last.id].clone();
                tx.execute("UPDATE sessions SET leaf_entry_id = ?2 WHERE id = ?1", params![id, &*copied_leaf])?;
                forked_entry_id = Some(copied_leaf);
            }
        }
        tx.execute(
            "INSERT INTO session_flows (session_id, flow_id, rev, chosen_by, flow)
             SELECT ?2, flow_id, rev, chosen_by, flow FROM session_flows WHERE session_id = ?1",
            params![session, id],
        )?;
        tx.execute(
            "INSERT INTO session_modes (session_id, mode) SELECT ?2, mode FROM session_modes WHERE session_id = ?1",
            params![session, id],
        )?;
        tx.execute(
            "INSERT INTO session_grants (session_id, tool) SELECT ?2, tool FROM session_grants WHERE session_id = ?1",
            params![session, id],
        )?;
        tx.execute(
            "INSERT INTO session_side_threads (session_id, root_session_id, forked_messages, forked_entry_id, read_only, promoted_at)
             VALUES (?1, ?2, ?3, ?4, 0, NULL)",
            params![id, root_id, forked_messages as i64, forked_entry_id.as_deref()],
        )?;
        let info = session_info(&tx, &id)?;
        let record = SideThreadRecord {
            session_id: info.id.clone(),
            root_session_id: Some(Arc::from(root_id)),
            forked_messages,
            forked_entry_id,
            promoted_at: None,
        };
        tx.commit()?;
        Ok((info, record))
    }

    /// The `/btw` side-thread metadata for `session`, if it was created as one.
    pub fn side_thread(&self, session: &str) -> anyhow::Result<Option<SideThreadRecord>> {
        let db = self.db();
        Ok(db
            .query_row(
                "SELECT session_id, root_session_id, forked_messages, forked_entry_id, read_only, promoted_at
                 FROM session_side_threads WHERE session_id = ?1",
                [session],
                side_thread_row,
            )
            .optional()?)
    }

    /// Active (unpromoted) `/btw` side threads anchored to `root_session`,
    /// newest first.
    pub fn side_threads_of(&self, root_session: &str) -> anyhow::Result<Vec<SideThreadRecord>> {
        let db = self.db();
        let mut statement = db.prepare(
            "SELECT st.session_id, st.root_session_id, st.forked_messages, st.forked_entry_id, st.read_only, st.promoted_at
             FROM session_side_threads st
             JOIN sessions s ON s.id = st.session_id
             WHERE st.root_session_id = ?1 AND st.promoted_at IS NULL
             ORDER BY s.updated_at DESC",
        )?;
        let rows = statement.query_map([root_session], side_thread_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Graduate a `/btw` side thread into a standalone task: clears its parent
    /// tether (`root_session_id` and `sessions.parent_session_id`) while
    /// keeping `forked_messages` and `forked_entry_id` for the fork divider.
    /// Returns true when a side-thread row was updated.
    pub fn promote_side_thread(&self, session: &str) -> anyhow::Result<bool> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let updated = tx.execute(
            "UPDATE session_side_threads
             SET read_only = 0, promoted_at = ?2, root_session_id = NULL
             WHERE session_id = ?1 AND promoted_at IS NULL",
            params![session, now_ms()],
        )?;
        if updated > 0 {
            tx.execute("UPDATE sessions SET parent_session_id = NULL WHERE id = ?1", [session])?;
        }
        tx.commit()?;
        Ok(updated > 0)
    }

    /// `auto`: a generated title, which never replaces one the user set.
    /// An empty title from the user clears it. Whether the title was kept.
    pub fn set_title(&self, session: &str, title: &str, auto: bool) -> anyhow::Result<bool> {
        let db = self.db();
        let info = session_info(&db, session)?;
        let title = title.trim();
        if auto && (title.is_empty() || (info.title.is_some() && !info.title_auto)) {
            return Ok(false);
        }
        let title = (!title.is_empty()).then_some(title);
        db.execute("UPDATE sessions SET title = ?2, title_auto = ?3 WHERE id = ?1", params![session, title, auto || title.is_none()])?;
        Ok(true)
    }

    /// Keep `mode` (`approvals.mode`: `yolo`, `write`, `ask`) as the one
    /// `session` runs on; `None` forgets it (it follows the config).
    pub fn set_approval_mode(&self, session: &str, mode: Option<&str>) -> anyhow::Result<()> {
        let db = self.db();
        match mode {
            Some(mode) => db.execute(
                "INSERT INTO session_modes (session_id, mode) VALUES (?1, ?2)
                 ON CONFLICT(session_id) DO UPDATE SET mode = ?2",
                params![session, mode],
            )?,
            None => db.execute("DELETE FROM session_modes WHERE session_id = ?1", [session])?,
        };
        Ok(())
    }

    /// The approval mode `session` last ran on; `None` when it kept none
    /// (a chat from before modes were kept, or one that followed the config).
    pub fn approval_mode(&self, session: &str) -> anyhow::Result<Option<String>> {
        Ok(self.db().query_row("SELECT mode FROM session_modes WHERE session_id = ?1", [session], |row| row.get(0)).optional()?)
    }

    /// Keep that `session` allows `tool` for the rest of it ("Any command,
    /// for this task only"), so it still does when reopened after a quit.
    pub fn add_grant(&self, session: &str, tool: &str) -> anyhow::Result<()> {
        self.db().execute("INSERT OR IGNORE INTO session_grants (session_id, tool) VALUES (?1, ?2)", params![session, tool])?;
        Ok(())
    }

    /// What `session` allows for the rest of it, as [`Self::add_grant`] kept.
    pub fn grants(&self, session: &str) -> anyhow::Result<Vec<String>> {
        let db = self.db();
        let mut statement = db.prepare("SELECT tool FROM session_grants WHERE session_id = ?1 ORDER BY tool")?;
        let grants = statement.query_map([session], |row| row.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(grants)
    }

    /// The newest non-empty sessions in `cwd`.
    pub fn list_recent(&self, cwd: &Path, limit: usize) -> anyhow::Result<Vec<SessionInfo>> {
        let db = self.db();
        let mut statement = db.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions s
             WHERE s.cwd = ?1 AND EXISTS (SELECT 1 FROM entries e WHERE e.session_id = s.id)
             ORDER BY s.updated_at DESC, s.id DESC LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![cwd_key(cwd), limit_param(limit)], session_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every non-empty session across all folders, newest first, at most
    /// `limit`, without scanning `entries_fts` or parsing entry JSON across
    /// the whole database.
    pub fn list_all_recent(&self, limit: usize) -> anyhow::Result<Vec<SessionInfo>> {
        let db = self.db();
        let mut statement = db.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions s
             WHERE EXISTS (SELECT 1 FROM entries e WHERE e.session_id = s.id)
             ORDER BY s.updated_at DESC, s.id DESC LIMIT ?1"
        ))?;
        let rows = statement.query_map([limit_param(limit)], session_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// First user prompt text for a single session (skipping injected project
    /// digest and memory blocks), stopping at the first matching entry.
    pub fn first_prompt_of(&self, session: &str) -> anyhow::Result<Option<String>> {
        let db = self.db();
        let mut statement = db.prepare_cached(
            "SELECT (SELECT json_extract(part.value, '$.text') FROM json_each(e.body, '$.message.content') part
                     WHERE json_extract(part.value, '$.type') = 'text'
                       AND substr(json_extract(part.value, '$.text'), 1, length(?2)) <> ?2
                       AND substr(json_extract(part.value, '$.text'), 1, length(?3)) <> ?3
                     ORDER BY part.key LIMIT 1)
             FROM entries e
             WHERE e.session_id = ?1 AND e.kind = 'message' AND json_extract(e.body, '$.message.role') = 'user'
             ORDER BY e.seq ASC LIMIT 1",
        )?;
        let prompt = statement
            .query_row(params![session, crate::prompt::digest::OPEN, crate::memory::OPEN], |row| row.get::<_, Option<String>>(0))
            .optional()?
            .flatten();
        Ok(prompt)
    }

    /// Count of interrupted/running Flock agents per session in one pass over
    /// `flock_agents` (empty when the table does not exist yet).
    pub fn interrupted_agent_sessions(&self) -> anyhow::Result<HashMap<Arc<str>, usize>> {
        let db = self.db();
        if !table_exists(&db, "flock_agents")? {
            return Ok(HashMap::new());
        }
        let mut statement = db.prepare(
            "SELECT session_id, COUNT(*) FROM flock_agents
             WHERE status IN ('interrupted', 'running')
             GROUP BY session_id",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
        let mut out = HashMap::new();
        for row in rows {
            let (id, count) = row?;
            let count = usize::try_from(count).unwrap_or_default();
            if count > 0 {
                out.insert(Arc::<str>::from(id), count);
            }
        }
        Ok(out)
    }

    /// Whether `session`'s active branch ends in an interrupted turn
    /// ([`super::interrupted_turn`]), walking backward from its leaf one entry
    /// at a time and stopping immediately at `TURN_END` or `TURN_START` instead
    /// of deserializing the entire branch.
    pub fn is_turn_interrupted(&self, session: &str) -> anyhow::Result<bool> {
        let db = self.db();
        let Some(mut cursor) = find_session(&db, session)?.and_then(|info| info.leaf) else {
            return Ok(false);
        };
        let mut statement = db.prepare_cached("SELECT parent_id, kind, body FROM entries WHERE id = ?1 AND session_id = ?2")?;
        let mut unfinished: Option<bool> = None;
        for _ in 0..MAX_BRANCH_HOPS {
            let Some((parent_id, kind, body_str)) = statement
                .query_row(params![cursor.as_ref(), session], |row| {
                    Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })
                .optional()?
            else {
                break;
            };
            if kind == "custom" {
                let body: EntryBody = serde_json::from_str(&body_str)?;
                if let EntryBody::Custom { custom_type, .. } = body {
                    if custom_type == super::context::TURN_END {
                        return Ok(false);
                    }
                    if custom_type == super::context::TURN_START {
                        return Ok(unfinished.unwrap_or(false));
                    }
                }
            } else if kind == "message" && unfinished.is_none() {
                let body: EntryBody = serde_json::from_str(&body_str)?;
                if let EntryBody::Message { message } = body {
                    unfinished = match &message {
                        Message::User(_) => Some(true),
                        Message::ToolResult(_) => None,
                        Message::Assistant(reply) => {
                            let failed = matches!(reply.stop_reason, dove_llm::StopReason::Error | dove_llm::StopReason::Aborted);
                            Some(!failed && reply.content.iter().any(|block| matches!(block, Content::ToolCall { .. })))
                        }
                    };
                }
            }
            match parent_id {
                Some(parent) => cursor = parent.into(),
                None => break,
            }
        }
        Ok(false)
    }

    /// Every non-empty session, newest first, at most `limit`, with what a
    /// chat history shows of it. Four statements, each one pass over its
    /// table, whatever the number of sessions.
    pub fn chats(&self, limit: usize) -> anyhow::Result<Vec<ChatSummary>> {
        let db = self.scan_db()?;
        let mut statement = db.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions s
             WHERE EXISTS (SELECT 1 FROM entries e WHERE e.session_id = s.id)
             ORDER BY s.updated_at DESC, s.id DESC LIMIT ?1"
        ))?;
        let sessions = statement.query_map([limit_param(limit)], session_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut messages: HashMap<String, u64> = HashMap::new();
        let mut statement = db.prepare("SELECT session_id, COUNT(*) FROM entries_fts GROUP BY session_id")?;
        for row in statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))? {
            let (session, count) = row?;
            messages.insert(session, u64::try_from(count).unwrap_or_default());
        }
        // SQLite takes a bare column from the row that holds the MAX/MIN.
        let mut models: HashMap<String, String> = HashMap::new();
        let mut statement = db.prepare(
            "SELECT session_id, json_extract(body, '$.message.provider'), json_extract(body, '$.message.model'), MAX(seq)
             FROM entries WHERE kind = 'message' AND json_extract(body, '$.message.role') = 'assistant'
             GROUP BY session_id",
        )?;
        let rows = statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)))?;
        for row in rows {
            if let (session, provider, Some(model)) = row? {
                let model = match provider {
                    Some(provider) if !provider.is_empty() => format!("{provider}/{model}"),
                    _ => model,
                };
                models.insert(session, model);
            }
        }
        let mut prompts = first_prompts(&db)?;
        let mut sources: HashMap<String, String> = HashMap::new();
        if table_exists(&db, "session_imports")? {
            let mut statement = db.prepare("SELECT session_id, source FROM session_imports WHERE source <> 'dove'")?;
            for row in statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
                let (session, source) = row?;
                sources.insert(session, source);
            }
        }
        Ok(sessions
            .into_iter()
            .map(|session| ChatSummary {
                messages: messages.get(&*session.id).copied().unwrap_or_default(),
                model: models.remove(&*session.id),
                first_prompt: prompts.remove(&*session.id),
                source: sources.remove(&*session.id),
                session,
            })
            .collect())
    }

    /// How many of the agents `session` had started dove's closing cut off:
    /// `interrupted`, or still `running` when dove went away before it could
    /// say how they ended (the bus turns those into `interrupted` once the
    /// session reopens). With [`super::interrupted_turn`] of its branch,
    /// whether a chat no dove has open waits for a Resume rather than having
    /// ended.
    pub fn interrupted_agents(&self, session: &str) -> anyhow::Result<usize> {
        let db = self.db();
        if !table_exists(&db, "flock_agents")? {
            return Ok(0);
        }
        let count: i64 = db.query_row(
            "SELECT COUNT(*) FROM flock_agents WHERE session_id = ?1 AND status IN ('interrupted', 'running')",
            [session],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or_default())
    }

    /// Delete `session`: its entries, their full-text rows and what the
    /// Flock bus kept of its run (its agents, their transcripts, messages
    /// and board) when those tables exist. Sessions forked from it keep
    /// their copies.
    pub fn delete(&self, session: &str) -> anyhow::Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        session_info(&tx, session)?;
        tx.execute("DELETE FROM entries_fts WHERE session_id = ?1", [session])?;
        tx.execute("DELETE FROM entries WHERE session_id = ?1", [session])?;
        tx.execute("DELETE FROM sessions WHERE id = ?1", [session])?;
        for table in RUN_TABLES {
            if table_exists(&tx, table)? {
                tx.execute(&format!("DELETE FROM {table} WHERE session_id = ?1"), [session])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// What assistant messages since `since_ms` (Unix ms) cost, in USD, by
    /// provider, the Flock agents' included. A forked session's copied
    /// messages count once (a copy's body is the original's).
    pub fn spend_since(&self, since_ms: i64) -> anyhow::Result<Vec<(String, f64)>> {
        let db = self.scan_db()?;
        let mut statement = db.prepare(&format!(
            "SELECT json_extract(body, '$.message.provider') AS provider,
                    TOTAL(json_extract(body, '$.message.usage.cost.total'))
             FROM ({})
             WHERE json_extract(body, '$.message.role') = 'assistant' AND provider IS NOT NULL
             GROUP BY provider ORDER BY provider",
            answers(&db)?
        ))?;
        let rows = statement.query_map([since_ms], |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every assistant message since `since_ms` (Unix ms) with what it
    /// used and cost, the task it belongs to (a subagent's session counts
    /// as its parent's, a Flock agent's transcript as its lead's), that
    /// task's folder and the flow it ran: what Settings › Spending sums by
    /// day, model, flow and project. A forked session's copied messages
    /// count once. The replies kept aside count too ([`Self::record_aside`]):
    /// a one-shot action's is a task of its own, named by its label.
    pub fn usage_since(&self, since_ms: i64) -> anyhow::Result<Vec<UsageRecord>> {
        let db = self.scan_db()?;
        let mut statement = db.prepare(&format!(
            "SELECT e.created_at, COALESCE(s.parent_session_id, s.id, json_extract(e.body, '$.label')),
                    COALESCE(p.title, s.title, CASE WHEN s.id IS NULL THEN json_extract(e.body, '$.label') END), COALESCE(p.cwd, s.cwd, ''),
                    f.flow_id, json_extract(f.flow, '$.name'),
                    json_extract(e.body, '$.message.provider'), json_extract(e.body, '$.message.model'),
                    COALESCE(json_extract(e.body, '$.message.usage.input'), 0),
                    COALESCE(json_extract(e.body, '$.message.usage.output'), 0),
                    COALESCE(json_extract(e.body, '$.message.usage.cache_read'), 0),
                    COALESCE(json_extract(e.body, '$.message.usage.cache_write'), 0),
                    COALESCE(json_extract(e.body, '$.message.usage.cost.total'), 0.0)
             FROM ({}) e
             LEFT JOIN sessions s ON s.id = e.session_id
             LEFT JOIN sessions p ON p.id = s.parent_session_id
             LEFT JOIN session_flows f ON f.session_id = COALESCE(s.parent_session_id, s.id)
             WHERE json_extract(e.body, '$.message.role') = 'assistant'
               AND json_extract(e.body, '$.message.provider') IS NOT NULL
             ORDER BY e.created_at",
            answers(&db)?
        ))?;
        let rows = statement.query_map([since_ms], |row| {
            Ok(UsageRecord {
                at_ms: row.get(0)?,
                task: row.get(1)?,
                title: row.get(2)?,
                cwd: row.get(3)?,
                flow: row.get::<_, Option<String>>(4)?.map(|id| (id, row.get::<_, Option<String>>(5).ok().flatten().unwrap_or_default())),
                provider: row.get(6)?,
                model: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
                input: row.get::<_, i64>(8)?.max(0) as u64,
                output: row.get::<_, i64>(9)?.max(0) as u64,
                cache_read: row.get::<_, i64>(10)?.max(0) as u64,
                cache_write: row.get::<_, i64>(11)?.max(0) as u64,
                cost: row.get(12)?,
                first_prompt: None,
            })
        })?;
        let mut records = rows.collect::<rusqlite::Result<Vec<UsageRecord>>>()?;
        let untitled = |record: &UsageRecord| record.title.as_deref().is_none_or(|title| title.trim().is_empty());
        if records.iter().any(untitled) {
            let prompts = first_prompts(&db)?;
            for record in records.iter_mut().filter(|record| untitled(record)) {
                record.first_prompt = prompts.get(&record.task).cloned();
            }
        }
        Ok(records)
    }

    /// Keep what a paid reply that is no message of the conversation cost
    /// (its usage; not its text): of `session` (a retried attempt, a reply
    /// a guard dropped, compaction notes), or of none (a one-shot action,
    /// named by `label`).
    pub fn record_aside(&self, session: Option<&str>, label: &str, message: &AssistantMessage) -> anyhow::Result<()> {
        let body = serde_json::to_string(&Message::Assistant(AssistantMessage { content: Vec::new(), ..message.clone() }))?;
        self.db().execute(
            "INSERT INTO usage_asides (session_id, label, created_at, body) VALUES (?1, ?2, ?3, ?4)",
            params![session, label, now_ms(), body],
        )?;
        Ok(())
    }

    /// The models of `provider` its assistant messages came from, the most
    /// answers first (a fork's copies count once).
    pub fn models_used(&self, provider: &str) -> anyhow::Result<Vec<String>> {
        let db = self.scan_db()?;
        let mut statement = db.prepare(
            "SELECT json_extract(body, '$.message.model') AS model, COUNT(*) AS answers
             FROM (SELECT DISTINCT body FROM entries WHERE kind = 'message')
             WHERE json_extract(body, '$.message.role') = 'assistant'
               AND json_extract(body, '$.message.provider') = ?1 AND model IS NOT NULL
             GROUP BY model ORDER BY answers DESC, model",
        )?;
        let rows = statement.query_map([provider], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keep `flow` as the Flock flow `session` runs (replacing an earlier
    /// one: `SetFlow`), with why it runs it.
    pub fn set_session_flow(&self, session: &str, flow: &dove_flow::Flow, chosen_by: ChosenBy) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT INTO session_flows (session_id, flow_id, rev, chosen_by, flow) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(session_id) DO UPDATE SET flow_id = ?2, rev = ?3, chosen_by = ?4, flow = ?5",
            params![session, flow.id.as_str(), flow.rev, chosen_by_name(chosen_by), dove_flow::to_json(flow)],
        )?;
        Ok(())
    }

    /// The Flock flow `session` ran, as it ran; `None` when it kept none
    /// (a chat from before flows, or one whose snapshot no longer reads).
    pub fn session_flow(&self, session: &str) -> anyhow::Result<Option<(dove_flow::Flow, ChosenBy)>> {
        let row: Option<(String, String)> = self
            .db()
            .query_row("SELECT flow, chosen_by FROM session_flows WHERE session_id = ?1", [session], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let Some((flow, chosen_by)) = row else { return Ok(None) };
        match dove_flow::parse(&flow) {
            Ok(flow) => Ok(Some((flow, parse_chosen_by(&chosen_by)))),
            Err(error) => {
                log::warn!("session {session}: its Flock flow doesn't read: {error}");
                Ok(None)
            }
        }
    }

    /// A run of `session`'s flow began, fired by `trigger` (a node path).
    pub fn flow_run_started(&self, session: &str, run: &str, trigger: &str, at: i64) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT OR REPLACE INTO flow_runs (run_id, session_id, trigger, started_at) VALUES (?1, ?2, ?3, ?4)",
            params![run, session, trigger, at],
        )?;
        Ok(())
    }

    /// The last state of every node of `run` (a JSON object by node path).
    pub fn flow_run_nodes(&self, run: &str, nodes: &str) -> anyhow::Result<()> {
        self.db().execute("UPDATE flow_runs SET nodes = ?2 WHERE run_id = ?1", params![run, nodes])?;
        Ok(())
    }

    /// The project `run`'s change is measured from (`subagent::policy::Base`).
    pub fn flow_run_base(&self, run: &str, tree: &str) -> anyhow::Result<()> {
        self.db().execute("INSERT OR REPLACE INTO flow_run_bases (run_id, tree) VALUES (?1, ?2)", params![run, tree])?;
        Ok(())
    }

    /// `run` has changed `files` files, measured from its base.
    pub fn flow_run_changed(&self, run: &str, files: usize) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT OR REPLACE INTO flow_run_changes (run_id, files) VALUES (?1, ?2)",
            params![run, i64::try_from(files).unwrap_or(i64::MAX)],
        )?;
        Ok(())
    }

    /// What `run` has cost so far, while it runs: kept as it is spent, so a
    /// run dove's closing cuts off still counts what it spent. A finished
    /// run's cost (its end's) stays.
    pub fn flow_run_spent(&self, run: &str, cost_usd: f64) -> anyhow::Result<()> {
        self.db().execute("UPDATE flow_runs SET cost_usd = ?2 WHERE run_id = ?1 AND finished_at IS NULL", params![run, cost_usd])?;
        Ok(())
    }

    /// `run` finished at `at` with `outcome` (`success`, `failure: …`,
    /// `stopped`), having cost `cost_usd`.
    pub fn flow_run_finished(&self, run: &str, at: i64, outcome: &str, cost_usd: f64) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE flow_runs SET finished_at = ?2, outcome = ?3, cost_usd = ?4 WHERE run_id = ?1",
            params![run, at, outcome, cost_usd],
        )?;
        Ok(())
    }

    /// `session`'s newest run: its id, its nodes' last states and how it ended.
    pub fn last_flow_run(&self, session: &str) -> anyhow::Result<Option<SavedRun>> {
        Ok(self
            .db()
            .query_row(
                "SELECT r.run_id, r.nodes, r.outcome, COALESCE(r.finished_at - r.started_at, 0), r.cost_usd, r.started_at, b.tree, c.files
                 FROM flow_runs r LEFT JOIN flow_run_bases b ON b.run_id = r.run_id LEFT JOIN flow_run_changes c ON c.run_id = r.run_id
                 WHERE r.session_id = ?1 ORDER BY r.started_at DESC, r.run_id DESC LIMIT 1",
                [session],
                |row| {
                    Ok(SavedRun {
                        run: row.get(0)?,
                        nodes: row.get(1)?,
                        outcome: row.get(2)?,
                        duration_ms: u64::try_from(row.get::<_, i64>(3)?).unwrap_or_default(),
                        cost_usd: row.get(4)?,
                        started_at: row.get(5)?,
                        base: row.get(6)?,
                        files: row.get::<_, Option<i64>>(7)?.and_then(|files| usize::try_from(files).ok()),
                    })
                },
            )
            .optional()?)
    }

    /// Full-text search over message text, best first. Every word of
    /// `query` must match, as a prefix; FTS syntax in it is taken literally.
    pub fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|word| word.replace('"', ""))
            // Punctuation-only words tokenize to nothing.
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .map(|word| format!("\"{word}\"*"))
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let db = self.db();
        let mut statement = db.prepare(&format!(
            "SELECT {SESSION_COLUMNS}, entries_fts.entry_id, snippet(entries_fts, 0, '', '', '…', 16)
             FROM entries_fts JOIN sessions s ON s.id = entries_fts.session_id
             WHERE entries_fts MATCH ?1
             ORDER BY rank LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![terms.join(" "), limit_param(limit)], |row| {
            Ok(SearchHit { session: session_row(row)?, entry_id: row.get::<_, String>(8)?.into(), snippet: row.get(9)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest non-empty sessions a guard backtest reads: in `cwd` (when
    /// given), updated since `since_ms` (when given), at most `limit`.
    pub fn recent_sessions(&self, cwd: Option<&Path>, since_ms: Option<i64>, limit: usize) -> anyhow::Result<Vec<SessionInfo>> {
        let db = self.db();
        let mut statement = db.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions s
             WHERE (?1 IS NULL OR s.cwd = ?1) AND s.updated_at >= ?2
               AND EXISTS (SELECT 1 FROM entries e WHERE e.session_id = s.id)
             ORDER BY s.updated_at DESC, s.id DESC LIMIT ?3"
        ))?;
        let rows = statement.query_map(params![cwd.map(cwd_key), since_ms.unwrap_or(i64::MIN), limit_param(limit)], session_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The transcripts the Flock workers of `session` kept (`flock_entries`),
    /// with each worker's agent definition and role (`flock_agents`); none
    /// when the bus tables don't exist. Unreadable rows are skipped.
    pub fn worker_transcripts(&self, session: &str) -> anyhow::Result<Vec<WorkerTranscript>> {
        let db = self.db();
        let exists = |table: &str| -> anyhow::Result<bool> {
            Ok(db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |_| Ok(())).optional()?.is_some())
        };
        if !exists("flock_entries")? {
            return Ok(Vec::new());
        }
        let mut agents: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
        if exists("flock_agents")? {
            let mut statement = db.prepare("SELECT name, agent, role FROM flock_agents WHERE session_id = ?1")?;
            let rows = statement.query_map([session], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?))
            })?;
            for row in rows {
                let (name, agent, role) = row?;
                agents.insert(name, (agent, role));
            }
        }
        let mut statement = db.prepare("SELECT agent, entry FROM flock_entries WHERE session_id = ?1 ORDER BY agent, seq")?;
        let rows = statement.query_map([session], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        let mut out: Vec<WorkerTranscript> = Vec::new();
        for row in rows {
            let (name, text) = row?;
            let Some(entry) = worker_entry(&text) else { continue };
            if out.last().is_none_or(|last| last.name != name) {
                let (agent, role) = agents.get(&name).cloned().unwrap_or_default();
                out.push(WorkerTranscript { name: name.clone(), agent, role, entries: Vec::new() });
            }
            out.last_mut().expect("pushed").entries.push(entry);
        }
        Ok(out)
    }

    /// Every non-empty session in `dove.db`, newest first (used by export/backup).
    pub fn list_all_sessions(&self) -> anyhow::Result<Vec<SessionInfo>> {
        let db = self.db();
        let mut statement = db.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions s
             WHERE EXISTS (SELECT 1 FROM entries e WHERE e.session_id = s.id)
             ORDER BY s.updated_at DESC, s.id DESC"
        ))?;
        let rows = statement.query_map([], session_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every entry in `session`, in `seq` order (including non-active branches),
    /// for lossless backup and restore.
    pub fn all_entries(&self, session: &str) -> anyhow::Result<Vec<Entry>> {
        let db = self.db();
        session_info(&db, session)?;
        let mut statement =
            db.prepare("SELECT id, parent_id, seq, body, created_at FROM entries WHERE session_id = ?1 ORDER BY seq ASC")?;
        let rows = statement.query_map([session], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (id, parent_id, seq, body, created_at) = row?;
            let body = serde_json::from_str(&body).with_context(|| format!("decoding entry {id}"))?;
            entries.push(Entry { id: id.into(), parent_id: parent_id.map(Arc::from), seq, created_at, body });
        }
        Ok(entries)
    }

    /// All recorded imports keyed by `(source, source_id)`, including each
    /// session's current highest entry sequence so callers can detect local
    /// continuations.
    pub fn import_records(&self) -> anyhow::Result<HashMap<(String, String), ImportRecord>> {
        let db = self.db();
        if !table_exists(&db, "session_imports")? {
            return Ok(HashMap::new());
        }
        let mut statement = db.prepare(
            "SELECT si.session_id, si.source, si.source_id, si.source_path, si.source_updated_at,
                    si.imported_at, si.fingerprint, si.imported_seq_max,
                    COALESCE((SELECT MAX(e.seq) FROM entries e WHERE e.session_id = si.session_id), -1)
             FROM session_imports si",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(ImportRecord {
                session_id: row.get::<_, String>(0)?.into(),
                source: row.get(1)?,
                source_id: row.get(2)?,
                source_path: row.get::<_, Option<String>>(3)?.map(PathBuf::from),
                source_updated_at: row.get(4)?,
                imported_at: row.get(5)?,
                fingerprint: row.get(6)?,
                imported_seq_max: row.get(7)?,
                current_seq_max: row.get(8)?,
            })
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let record = row?;
            map.insert((record.source.clone(), record.source_id.clone()), record);
        }
        Ok(map)
    }

    /// Import provenance for one session, if it was imported.
    pub fn import_record_for(&self, session: &str) -> anyhow::Result<Option<ImportRecord>> {
        let db = self.db();
        if !table_exists(&db, "session_imports")? {
            return Ok(None);
        }
        Ok(db
            .query_row(
                "SELECT si.session_id, si.source, si.source_id, si.source_path, si.source_updated_at,
                        si.imported_at, si.fingerprint, si.imported_seq_max,
                        COALESCE((SELECT MAX(e.seq) FROM entries e WHERE e.session_id = si.session_id), -1)
                 FROM session_imports si WHERE si.session_id = ?1",
                [session],
                |row| {
                    Ok(ImportRecord {
                        session_id: row.get::<_, String>(0)?.into(),
                        source: row.get(1)?,
                        source_id: row.get(2)?,
                        source_path: row.get::<_, Option<String>>(3)?.map(PathBuf::from),
                        source_updated_at: row.get(4)?,
                        imported_at: row.get(5)?,
                        fingerprint: row.get(6)?,
                        imported_seq_max: row.get(7)?,
                        current_seq_max: row.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    /// Import or restore one session atomically into `dove.db`.
    pub fn import_session(&self, spec: &ImportSessionSpec, mode: ImportMode) -> anyhow::Result<ImportOutcome> {
        if spec.entries.is_empty() {
            bail!("cannot import empty session {}:{}", spec.source, spec.source_id);
        }
        let mut db = self.db();
        let tx = db.transaction()?;
        let now = now_ms();

        let existing: Option<(String, String, i64, i64)> = tx
            .query_row(
                "SELECT si.session_id, si.fingerprint, si.imported_seq_max,
                        COALESCE((SELECT MAX(e.seq) FROM entries e WHERE e.session_id = si.session_id), -1)
                 FROM session_imports si
                 WHERE si.source = ?1 AND si.source_id = ?2",
                params![spec.source, spec.source_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        let preferred_session_id = match spec.preferred_session_id.as_deref() {
            Some(preferred) if !preferred.is_empty() && crate::tools::util::is_safe_session_id(preferred) => Some(preferred),
            Some(preferred) if !preferred.is_empty() => {
                log::warn!("ignoring unsafe preferred_session_id `{}` during session import", preferred.escape_debug());
                None
            }
            _ => None,
        };

        // Also check whether a native session with `preferred_session_id` already exists
        // (for restoring a Dove backup onto a machine that already has the session).
        let native_match: Option<String> = if existing.is_none()
            && let Some(preferred) = preferred_session_id
        {
            tx.query_row("SELECT id FROM sessions WHERE id = ?1", [preferred], |row| row.get(0)).optional()?
        } else {
            None
        };

        if let Some(existing_id) = native_match {
            match mode {
                ImportMode::SkipExisting | ImportMode::UpdateIfChanged => {
                    tx.commit()?;
                    return Ok(ImportOutcome::Skipped { session_id: existing_id.into() });
                }
                ImportMode::ImportCopy => {}
            }
        }

        let mut effective_source_id = spec.source_id.clone();
        let updating_session: Option<String> = match existing {
            Some((existing_id, existing_fp, imported_seq_max, current_seq_max)) => match mode {
                ImportMode::SkipExisting => {
                    tx.commit()?;
                    return Ok(ImportOutcome::Skipped { session_id: existing_id.into() });
                }
                ImportMode::UpdateIfChanged => {
                    if existing_fp == spec.fingerprint {
                        tx.commit()?;
                        return Ok(ImportOutcome::Skipped { session_id: existing_id.into() });
                    }
                    if imported_seq_max >= 0 && current_seq_max > imported_seq_max {
                        tx.commit()?;
                        return Ok(ImportOutcome::Diverged { session_id: existing_id.into() });
                    }
                    Some(existing_id)
                }
                ImportMode::ImportCopy => {
                    effective_source_id = format!("{}#copy-{}", spec.source_id, Uuid::now_v7());
                    None
                }
            },
            None => None,
        };

        let (session_id, is_update) = if let Some(id) = updating_session {
            tx.execute("DELETE FROM entries_fts WHERE session_id = ?1", [&id])?;
            tx.execute("DELETE FROM entries WHERE session_id = ?1", [&id])?;
            // Preserve user-set title if `title_auto == 0`.
            let keep_title: Option<(Option<String>, bool)> = tx
                .query_row("SELECT title, title_auto FROM sessions WHERE id = ?1", [&id], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            let (title, title_auto) = match keep_title {
                Some((Some(existing_title), false)) if !existing_title.trim().is_empty() => (Some(existing_title), false),
                _ => (spec.title.clone(), spec.title_auto),
            };
            tx.execute(
                "UPDATE sessions SET cwd = ?2, title = ?3, title_auto = ?4, created_at = ?5, updated_at = ?6, leaf_entry_id = NULL
                 WHERE id = ?1",
                params![id, cwd_key(&spec.cwd), title, title_auto, spec.created_at, spec.updated_at],
            )?;
            (id, true)
        } else {
            let id = match (mode, preferred_session_id) {
                (ImportMode::ImportCopy, _) => Uuid::now_v7().to_string(),
                (_, Some(preferred)) => {
                    let exists: Option<i64> =
                        tx.query_row("SELECT 1 FROM sessions WHERE id = ?1", [preferred], |row| row.get(0)).optional()?;
                    if exists.is_some() { Uuid::now_v7().to_string() } else { preferred.to_owned() }
                }
                _ => Uuid::now_v7().to_string(),
            };
            tx.execute(
                "INSERT INTO sessions (id, cwd, title, title_auto, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, cwd_key(&spec.cwd), spec.title, spec.title_auto, spec.created_at, spec.updated_at],
            )?;
            (id, false)
        };

        // Pre-allocate fresh UUID v7s for every imported entry so cross-references
        // (`parent_id`, `Compaction.first_kept_entry_id`, `BranchSummary.from_id`,
        // `Label.target_id`) remain valid even across forward/backward links.
        let mut renamed: HashMap<EntryId, EntryId> = HashMap::with_capacity(spec.entries.len());
        let mut new_ids: Vec<EntryId> = Vec::with_capacity(spec.entries.len());
        for entry in &spec.entries {
            let fresh: EntryId = Uuid::now_v7().to_string().into();
            renamed.insert(Arc::from(entry.id.as_str()), fresh.clone());
            new_ids.push(fresh);
        }

        let mut last_id: Option<EntryId> = None;
        for (seq, (entry, fresh_id)) in spec.entries.iter().zip(new_ids.iter()).enumerate() {
            let parent = entry.parent_id.as_deref().and_then(|pid| renamed.get(pid)).map(|p| &**p);
            let body = renamed_body(&entry.body, &renamed);
            insert_entry(&tx, &session_id, fresh_id, parent, seq as i64, &body, entry.created_at)?;
            last_id = Some(fresh_id.clone());
        }

        let leaf_id = spec.leaf_id.as_deref().and_then(|wanted| renamed.get(wanted)).cloned().or(last_id);
        tx.execute("UPDATE sessions SET leaf_entry_id = ?2 WHERE id = ?1", params![session_id, leaf_id.as_deref()])?;

        if let Some(mode_name) = spec.approval_mode.as_deref() {
            tx.execute(
                "INSERT INTO session_modes (session_id, mode) VALUES (?1, ?2)
                 ON CONFLICT(session_id) DO UPDATE SET mode = ?2",
                params![session_id, mode_name],
            )?;
        }

        let imported_seq_max = if spec.exclude_imported_usage { (spec.entries.len() as i64) - 1 } else { -1 };
        let source_path_str = spec.source_path.as_ref().map(|p| p.to_string_lossy().into_owned());
        tx.execute(
            "INSERT INTO session_imports (session_id, source, source_id, source_path, source_updated_at, imported_at, fingerprint, imported_seq_max)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(session_id) DO UPDATE SET
               source = excluded.source,
               source_id = excluded.source_id,
               source_path = excluded.source_path,
               source_updated_at = excluded.source_updated_at,
               imported_at = excluded.imported_at,
               fingerprint = excluded.fingerprint,
               imported_seq_max = excluded.imported_seq_max",
            params![
                session_id,
                spec.source,
                effective_source_id,
                source_path_str,
                spec.updated_at,
                now,
                spec.fingerprint,
                imported_seq_max
            ],
        )?;

        tx.commit()?;
        if is_update {
            Ok(ImportOutcome::Updated { session_id: session_id.into() })
        } else {
            Ok(ImportOutcome::Imported { session_id: session_id.into() })
        }
    }

    /// Create an atomic, consistent single-file SQLite backup snapshot of `dove.db`
    /// using `VACUUM INTO`. Safe while WAL mode is active on Windows, macOS, and Linux.
    pub fn backup_sqlite(&self, dest: &Path) -> anyhow::Result<()> {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let file_name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("dove-backup.db");
        let tmp = dest.with_file_name(format!(".{file_name}.{}.tmp", Uuid::now_v7()));
        let _ = std::fs::remove_file(&tmp);
        let tmp_str = tmp.to_string_lossy().into_owned();
        {
            let db = self.db();
            if let Err(err) = db.execute("VACUUM INTO ?1", [&tmp_str]) {
                let _ = std::fs::remove_file(&tmp);
                return Err(err).with_context(|| format!("backing up database into {}", dest.display()));
            }
        }
        let _ = dove_os::paths::set_owner_only(&tmp);
        if dest.exists() {
            // On Windows, `fs::rename` fails if the destination already exists.
            std::fs::remove_file(dest).with_context(|| format!("replacing existing {}", dest.display()))?;
        }
        std::fs::rename(&tmp, dest).with_context(|| format!("moving backup to {}", dest.display()))?;
        let _ = dove_os::paths::set_owner_only(dest);
        Ok(())
    }

    /// Save an automatic pre-import backup under `<agent_dir>/backups/` and keep
    /// only the newest 5 pre-import snapshots.
    pub fn auto_backup_before_import(&self, agent_dir: &Path) -> anyhow::Result<PathBuf> {
        let dir = agent_dir.join("backups");
        dove_os::paths::ensure_private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let dest = dir.join(format!("dove-pre-import-{}.db", now_ms()));
        self.backup_sqlite(&dest)?;
        prune_old_backups(&dir, "dove-pre-import-", 5);
        Ok(dest)
    }
}

fn prune_old_backups(dir: &Path, prefix: &str, keep: usize) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(prefix) && n.ends_with(".db")))
        .collect();
    files.sort();
    if files.len() > keep {
        for old in &files[..files.len() - keep] {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// A Flock worker's kept transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerTranscript {
    /// Its unique name in the run.
    pub name: String,
    /// Its agent definition (`worker`, `runner`, a custom one).
    pub agent: Option<String>,
    pub role: Option<String>,
    pub entries: Vec<Entry>,
}

/// A `flock_entries` row (`subagent::bus` writes it) as an entry.
pub(crate) fn worker_entry(text: &str) -> Option<Entry> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(Entry {
        id: value["id"].as_str()?.into(),
        parent_id: value["parentId"].as_str().map(Into::into),
        seq: value["seq"].as_i64()?,
        created_at: value["createdAt"].as_i64().unwrap_or_default(),
        body: serde_json::from_value(value["body"].clone()).ok()?,
    })
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn chosen_by_name(chosen_by: ChosenBy) -> &'static str {
    match chosen_by {
        ChosenBy::Chat => "chat",
        ChosenBy::Project => "project",
        ChosenBy::Default => "default",
        ChosenBy::Builtin => "builtin",
    }
}

fn parse_chosen_by(name: &str) -> ChosenBy {
    match name {
        "chat" => ChosenBy::Chat,
        "project" => ChosenBy::Project,
        "default" => ChosenBy::Default,
        _ => ChosenBy::Builtin,
    }
}

/// `sessions.cwd`: the path as given, without a trailing separator.
fn cwd_key(cwd: &Path) -> String {
    let text = cwd.to_string_lossy();
    let trimmed = text.trim_end_matches(['/', '\\']);
    // A filesystem root (`/`, `C:\`) stays whole.
    if trimmed.is_empty() || trimmed.ends_with(':') { text.into_owned() } else { trimmed.to_owned() }
}

fn limit_param(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn session_row(row: &Row<'_>) -> rusqlite::Result<SessionInfo> {
    Ok(SessionInfo {
        id: row.get::<_, String>(0)?.into(),
        cwd: PathBuf::from(row.get::<_, String>(1)?),
        title: row.get(2)?,
        title_auto: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        leaf: row.get::<_, Option<String>>(6)?.map(Arc::from),
        parent_session: row.get::<_, Option<String>>(7)?.map(Arc::from),
    })
}

fn side_thread_row(row: &Row<'_>) -> rusqlite::Result<SideThreadRecord> {
    let forked_messages: i64 = row.get(2)?;
    Ok(SideThreadRecord {
        session_id: row.get::<_, String>(0)?.into(),
        root_session_id: row.get::<_, Option<String>>(1)?.map(Arc::from),
        forked_messages: usize::try_from(forked_messages).unwrap_or_default(),
        forked_entry_id: row.get::<_, Option<String>>(3)?.map(Arc::from),
        promoted_at: row.get(5)?,
    })
}

fn is_visible_chat_entry(body: &EntryBody) -> bool {
    match body {
        EntryBody::Message { message: Message::User(_) } => true,
        EntryBody::Message { message: Message::Assistant(assistant) } => {
            assistant.content.iter().any(|part| matches!(part, Content::Text { text, .. } if !text.trim().is_empty()))
        }
        _ => false,
    }
}

fn find_session(db: &Connection, id: &str) -> anyhow::Result<Option<SessionInfo>> {
    let query = format!("SELECT {SESSION_COLUMNS} FROM sessions s WHERE s.id = ?1");
    Ok(db.query_row(&query, [id], session_row).optional()?)
}

fn session_info(db: &Connection, id: &str) -> anyhow::Result<SessionInfo> {
    find_session(db, id)?.ok_or_else(|| anyhow!("no session {id}"))
}

fn table_exists(db: &Connection, table: &str) -> rusqlite::Result<bool> {
    Ok(db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |_| Ok(())).optional()?.is_some())
}

/// The messages since `?1` (Unix ms), each once (`session_id`,
/// `created_at`, `body`): the sessions' own, the transcripts the Flock bus
/// keeps of a task's agents (`flock_entries`, when the bus ran here), which
/// are no session of their own and belong to their lead's, and the replies
/// kept aside (`usage_asides`, with their `label`). A copy (a fork's, a
/// resumed agent's) counts where it first was.
fn answers(db: &Connection) -> rusqlite::Result<String> {
    let exclude_imported = if table_exists(db, "session_imports")? {
        "AND NOT EXISTS (SELECT 1 FROM session_imports si WHERE si.session_id = entries.session_id AND si.imported_seq_max >= 0 AND entries.seq <= si.imported_seq_max)"
    } else {
        ""
    };
    let own = format!(
        "SELECT session_id, created_at, body FROM entries
         WHERE rowid IN (SELECT MIN(rowid) FROM entries WHERE kind = 'message' AND created_at >= ?1 {exclude_imported} GROUP BY body)"
    );
    let asides =
        "SELECT session_id, created_at, json_object('message', json(body), 'label', label) FROM usage_asides WHERE created_at >= ?1";
    if !table_exists(db, "flock_entries")? {
        return Ok(format!("{own} UNION ALL {asides}"));
    }
    Ok(format!(
        "{own}
         UNION ALL
         SELECT session_id, created_at, body FROM (
             SELECT session_id, json_extract(entry, '$.createdAt') AS created_at, json_extract(entry, '$.body') AS body, MIN(rowid)
             FROM flock_entries
             WHERE json_extract(entry, '$.body.type') = 'message' AND json_extract(entry, '$.createdAt') >= ?1
             GROUP BY body
         )
         UNION ALL
         {asides}"
    ))
}

/// Each session's first prompt: the first message's first text that is the
/// user's (injected project digest and project memory blocks aren't).
fn first_prompts(db: &Connection) -> rusqlite::Result<HashMap<String, String>> {
    let mut statement = db.prepare(
        "SELECT opening.session_id,
                (SELECT json_extract(part.value, '$.text') FROM json_each(opening.body, '$.message.content') part
                 WHERE json_extract(part.value, '$.type') = 'text'
                   AND substr(json_extract(part.value, '$.text'), 1, length(?1)) <> ?1
                   AND substr(json_extract(part.value, '$.text'), 1, length(?2)) <> ?2
                 ORDER BY part.key LIMIT 1)
         FROM (SELECT session_id, body, MIN(seq) FROM entries
               WHERE kind = 'message' AND json_extract(body, '$.message.role') = 'user'
               GROUP BY session_id) opening",
    )?;
    let rows = statement.query_map([crate::prompt::digest::OPEN, crate::memory::OPEN], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut prompts = HashMap::new();
    for row in rows {
        if let (session, Some(text)) = row? {
            prompts.insert(session, text);
        }
    }
    Ok(prompts)
}

/// Insert one entry row and, for user and assistant text, its full-text row.
fn insert_entry(
    db: &Connection,
    session: &str,
    id: &str,
    parent: Option<&str>,
    seq: i64,
    body: &EntryBody,
    created_at: i64,
) -> anyhow::Result<()> {
    let json = serde_json::to_value(body)?;
    let kind = json.get("type").and_then(|kind| kind.as_str()).unwrap_or_default();
    db.execute(
        "INSERT INTO entries (id, session_id, parent_id, seq, kind, body, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, session, parent, seq, kind, json.to_string(), created_at],
    )?;
    if let EntryBody::Message {
        message: Message::User(UserMessage { content, .. }) | Message::Assistant(AssistantMessage { content, .. }),
    } = body
    {
        let text = joined_text(content);
        if !text.trim().is_empty() {
            db.execute("INSERT INTO entries_fts (text, session_id, entry_id) VALUES (?1, ?2, ?3)", params![text, session, id])?;
        }
    }
    Ok(())
}

/// The text blocks of a message, joined by newlines.
fn joined_text(content: &[Content]) -> String {
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|block| match block {
            // The project digest and project memory ledger opening a first message aren't the user's.
            Content::Text { text, .. } if !crate::prompt::digest::is_digest(text) && !crate::memory::is_memory(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

/// An entry's place in its session, without its body.
struct Link {
    id: String,
    seq: i64,
    kind: String,
}

/// The root → `entry` path in `session` (empty when `entry` isn't in it),
/// without the bodies: those are nearly all of a long chat's size.
fn links_to(db: &Connection, session: &str, entry: &str) -> anyhow::Result<Vec<Link>> {
    let mut statement = db.prepare_cached("SELECT id, parent_id, seq, kind FROM entries WHERE session_id = ?1")?;
    let rows = statement.query_map([session], |row| {
        Ok((row.get::<_, String>(0)?, (row.get::<_, Option<String>>(1)?, row.get::<_, i64>(2)?, row.get::<_, String>(3)?)))
    })?;
    let mut entries: HashMap<String, (Option<String>, i64, String)> = rows.collect::<Result<_, _>>()?;
    let mut path = Vec::new();
    let mut next = Some(entry.to_owned());
    // Each entry is taken once, so a corrupt cycle ends.
    while let Some((id, (parent, seq, kind))) = next.and_then(|id| entries.remove_entry(&id)) {
        path.push(Link { id, seq, kind });
        next = parent;
    }
    path.reverse();
    Ok(path)
}

/// The entries of `path`, in its order.
fn read_entries(db: &Connection, session: &str, path: &[Link]) -> anyhow::Result<Vec<Entry>> {
    let places: HashMap<i64, usize> = path.iter().enumerate().map(|(place, link)| (link.seq, place)).collect();
    let (Some(first), Some(last)) = (places.keys().min(), places.keys().max()) else { return Ok(Vec::new()) };
    let mut statement = db.prepare_cached(
        "SELECT seq, id, parent_id, body, created_at FROM entries WHERE session_id = ?1 AND seq BETWEEN ?2 AND ?3 ORDER BY seq",
    )?;
    let mut rows = statement.query(params![session, first, last])?;
    let mut entries = Vec::with_capacity(path.len());
    while let Some(row) = rows.next()? {
        let seq = row.get(0)?;
        // Another branch's.
        let Some(place) = places.get(&seq) else { continue };
        let (id, parent_id): (String, Option<String>) = (row.get(1)?, row.get(2)?);
        let body = serde_json::from_str(row.get_ref(3)?.as_str()?).with_context(|| format!("decoding entry {id}"))?;
        entries.push((*place, Entry { id: id.into(), parent_id: parent_id.map(Arc::from), seq, created_at: row.get(4)?, body }));
    }
    entries.sort_by_key(|(place, _)| *place);
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

/// The entries of `path` that [`build_context`] makes the same context of
/// as of all of them: from the newest compaction's first kept one on, and
/// before those the ones that say the model and the effort in force.
fn context_entries(db: &Connection, session: &str, path: &[Link]) -> anyhow::Result<Vec<Entry>> {
    let Some(at) = path.iter().rposition(|link| link.kind == "compaction") else { return read_entries(db, session, path) };
    let one = |place: usize| read_entries(db, session, &path[place..=place]);
    let from = match one(at)?.pop().map(|entry| entry.body) {
        Some(EntryBody::Compaction { first_kept_entry_id, .. }) => {
            path[..at].iter().position(|link| *link.id == *first_kept_entry_id).unwrap_or(at)
        }
        _ => at,
    };
    let sent = read_entries(db, session, &path[from..])?;
    let before = |kind: &str| path[..from].iter().rposition(|link| link.kind == kind);
    let mut entries = Vec::new();
    if let Some(place) = before("thinking_level_change") {
        entries.extend(one(place)?);
    }
    if let Some(place) = before("model_change") {
        entries.extend(one(place)?);
    } else {
        // No model was chosen by then: the latest reply says which one ran.
        let replied = |entry: &Entry| matches!(entry.body, EntryBody::Message { message: Message::Assistant(_) });
        if !sent.iter().any(replied) {
            for place in (0..from).rev().filter(|place| path[*place].kind == "message") {
                if let Some(entry) = one(place)?.pop().filter(replied) {
                    entries.push(entry);
                    break;
                }
            }
        }
    }
    entries.extend(sent);
    Ok(entries)
}

/// The root → `entry` path in `session` (empty when `entry` isn't in it).
fn path_to(db: &Connection, session: &str, entry: &str) -> anyhow::Result<Vec<Entry>> {
    read_entries(db, session, &links_to(db, session, entry)?)
}

/// `body` with its references to copied entries renamed to the copies.
fn renamed_body(body: &EntryBody, renamed: &HashMap<EntryId, EntryId>) -> EntryBody {
    let rename = |id: &EntryId| renamed.get(id).unwrap_or(id).clone();
    match body {
        EntryBody::Compaction { summary, first_kept_entry_id, tokens_before } => EntryBody::Compaction {
            summary: summary.clone(),
            first_kept_entry_id: rename(first_kept_entry_id),
            tokens_before: *tokens_before,
        },
        EntryBody::BranchSummary { from_id, summary } => EntryBody::BranchSummary { from_id: rename(from_id), summary: summary.clone() },
        EntryBody::Label { target_id, label } => EntryBody::Label { target_id: rename(target_id), label: label.clone() },
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use dove_llm::Effort;
    use serde_json::json;

    use super::{SCHEMA, SavedRun, SessionStore, build_context};
    use crate::session::EntryBody;
    use crate::session::testing::{TempDir, assistant, assistant_with, message, text_of, tool_call, tool_result, user};

    fn memory() -> SessionStore {
        SessionStore::init(rusqlite::Connection::open_in_memory().unwrap()).unwrap()
    }

    fn texts(store: &SessionStore, session: &str) -> Vec<String> {
        store.context(session).unwrap().messages.iter().map(text_of).collect()
    }

    #[test]
    fn schema_applies_with_fts5() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute("INSERT INTO entries_fts (text, session_id, entry_id) VALUES ('hashline tags', 's', 'e')", []).unwrap();
        let hits: i64 = db.query_row("SELECT count(*) FROM entries_fts WHERE entries_fts MATCH 'hashline'", [], |row| row.get(0)).unwrap();
        assert_eq!(hits, 1);
    }

    #[test]
    fn append_chains_entries_and_moves_the_leaf() {
        let store = memory();
        let session = store.create(Path::new("/work/dove")).unwrap();
        assert_eq!(store.leaf(&session.id).unwrap(), None);
        assert!(store.branch(&session.id).unwrap().is_empty());

        let first = store.append(&session.id, message(user("one"))).unwrap();
        let second = store.append(&session.id, message(assistant("two"))).unwrap();
        assert_eq!(store.leaf(&session.id).unwrap(), Some(second.clone()));
        let branch = store.branch(&session.id).unwrap();
        assert_eq!(branch.iter().map(|e| e.id.clone()).collect::<Vec<_>>(), vec![first.clone(), second]);
        assert_eq!(branch[0].parent_id, None);
        assert_eq!(branch[1].parent_id, Some(first));
        assert_eq!((branch[0].seq, branch[1].seq), (0, 1));
        assert!(store.append("missing", message(user("x"))).is_err());
    }

    #[test]
    fn chats_list_newest_first_with_counts_models_and_first_prompts_and_delete_takes_a_run_away() {
        use dove_llm::{StopReason, Usage};
        let store = memory();
        let old = store.create(Path::new("/work/a")).unwrap().id;
        store.append(&old, message(user("first question"))).unwrap();
        let steps = vec![tool_call("c1", "read", json!({ "path": "x" }))];
        store.append(&old, message(assistant_with(steps, StopReason::ToolUse, Usage::default()))).unwrap();
        store.append(&old, message(tool_result("c1", "contents"))).unwrap();
        store.append(&old, message(assistant("answer"))).unwrap();
        store.create(Path::new("/work/empty")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let new = store.create(Path::new("/work/b")).unwrap().id;
        store.append(&new, message(user("second"))).unwrap();
        store.set_title(&new, "Named", false).unwrap();

        let chats = store.chats(10).unwrap();
        let ids: Vec<&str> = chats.iter().map(|chat| &*chat.session.id).collect();
        assert_eq!(ids, [&*new, &*old], "newest first, empty sessions left out");
        assert_eq!(chats[1].messages, 2, "the prompt and the answer; tool steps don't count");
        assert_eq!(chats[1].model.as_deref(), Some("anthropic/claude-test"));
        assert_eq!(chats[1].first_prompt.as_deref(), Some("first question"));
        assert_eq!((chats[0].messages, chats[0].model.as_deref()), (1, None));
        assert_eq!(chats[0].session.title.as_deref(), Some("Named"));
        assert_eq!(store.chats(1).unwrap().len(), 1);

        let db = store.connection();
        db.execute_batch(
            "CREATE TABLE flock_entries (session_id TEXT NOT NULL, agent TEXT NOT NULL, seq INTEGER NOT NULL, entry TEXT NOT NULL)",
        )
        .unwrap();
        db.execute("INSERT INTO flock_entries (session_id, agent, seq, entry) VALUES (?1, 'Worker', 0, '{}')", [&*old]).unwrap();
        drop(db);
        store.delete(&old).unwrap();
        assert_eq!(store.chats(10).unwrap().len(), 1);
        assert!(store.search("answer", 10).unwrap().is_empty(), "its full-text rows went too");
        let left: i64 = store.connection().query_row("SELECT count(*) FROM flock_entries", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0, "the bus's rows of its run went too");
        assert!(store.delete(&old).is_err());
    }

    /// A task's first message opens with the project digest dove adds: the
    /// chat is named by the user's own words, never "<project-digest>".
    #[test]
    fn a_chat_is_named_by_its_first_prompt_not_the_project_digest() {
        use dove_llm::{Content, Message, UserMessage};
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        let digest = format!("{}\nsrc/\n</project-digest>", crate::prompt::digest::OPEN);
        let mem = format!("{}\n## Ledger\nfacts\n</project-memory>", crate::memory::OPEN);
        let content = [digest.as_str(), mem.as_str(), "Make the engine stronger"]
            .map(|text| Content::Text { text: text.into(), text_signature: None })
            .to_vec();
        store.append(&s, message(Message::User(UserMessage { content, timestamp: 1 }))).unwrap();
        store.append(&s, message(user("and faster"))).unwrap();
        assert_eq!(store.chats(10).unwrap()[0].first_prompt.as_deref(), Some("Make the engine stronger"));
        // Neither `<project-digest>` nor `<project-memory>` should be indexed in FTS.
        assert!(store.search("Ledger", 10).unwrap().is_empty());
    }

    #[test]
    fn the_agents_dove_closing_cut_off_are_counted() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        assert_eq!(store.interrupted_agents(&s).unwrap(), 0, "no Flock run here");
        let db = store.connection();
        db.execute_batch("CREATE TABLE flock_agents (session_id TEXT NOT NULL, name TEXT NOT NULL, status TEXT NOT NULL)").unwrap();
        for (name, status) in
            [("Search", "interrupted"), ("Table", "interrupted"), ("Reviewer", "running"), ("Review", "done"), ("Old", "stopped")]
        {
            db.execute("INSERT INTO flock_agents (session_id, name, status) VALUES (?1, ?2, ?3)", [&*s, name, status]).unwrap();
        }
        db.execute("INSERT INTO flock_agents (session_id, name, status) VALUES ('other', 'Search', 'interrupted')", []).unwrap();
        drop(db);
        assert_eq!(store.interrupted_agents(&s).unwrap(), 3, "a reviewer still running when dove went away is cut off too");
    }

    #[test]
    fn spend_adds_up_by_provider_and_counts_forks_once() {
        use dove_llm::{Content, Cost, StopReason, Usage};
        let costly = |text: &str, total: f64| {
            let usage = Usage { cost: Cost { total, ..Cost::default() }, ..Usage::default() };
            assistant_with(vec![Content::Text { text: text.into(), text_signature: None }], StopReason::Stop, usage)
        };
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        store.append(&s, message(user("q"))).unwrap();
        store.append(&s, message(costly("a", 0.5))).unwrap();
        let last = store.append(&s, message(costly("b", 0.25))).unwrap();
        store.fork(&s, &last).unwrap();
        assert_eq!(store.spend_since(0).unwrap(), vec![("anthropic".to_string(), 0.75)]);
        assert!(store.spend_since(i64::MAX).unwrap().is_empty());
        assert_eq!(store.models_used("anthropic").unwrap(), ["claude-test"]);
        assert!(store.models_used("openrouter").unwrap().is_empty());
    }

    #[test]
    fn usage_lists_each_answer_once_with_its_task() {
        use dove_llm::{Content, Cost, StopReason, Usage};
        let costly = |text: &str, total: f64| {
            let usage = Usage { input: 1000, output: 200, cost: Cost { total, ..Cost::default() }, ..Usage::default() };
            assistant_with(vec![Content::Text { text: text.into(), text_signature: None }], StopReason::Stop, usage)
        };
        let store = memory();
        let s = store.create(Path::new("/work/dove")).unwrap().id;
        store.append(&s, message(user("q"))).unwrap();
        let last = store.append(&s, message(costly("a", 0.5))).unwrap();
        store.fork(&s, &last).unwrap();
        let usage = store.usage_since(0).unwrap();
        assert_eq!(usage.len(), 1, "a fork's copy counts once; questions don't count");
        let answer = &usage[0];
        assert_eq!((answer.task.as_str(), answer.cwd.as_str(), answer.provider.as_str()), (&*s, "/work/dove", "anthropic"));
        assert_eq!((answer.input, answer.output, answer.cost), (1000, 200, 0.5));
        assert_eq!(answer.first_prompt.as_deref(), Some("q"), "a task with no title has its first prompt to be named by");
        assert!(store.usage_since(i64::MAX).unwrap().is_empty());
    }

    /// A Flock agent keeps its transcript on the bus, not in a session of
    /// its own: what it spent is its lead's task's, or "$ today" drops
    /// when the lead's turn ends and only the sessions are read again.
    #[test]
    fn a_flock_agents_answers_count_for_its_lead() {
        use dove_llm::{Content, Cost, StopReason, Usage};
        let costly = |text: &str, total: f64| {
            let usage = Usage { input: 3000, output: 300, cost: Cost { total, ..Cost::default() }, ..Usage::default() };
            assistant_with(vec![Content::Text { text: text.into(), text_signature: None }], StopReason::Stop, usage)
        };
        let store = memory();
        let lead = store.create(Path::new("/work/todo")).unwrap().id;
        store.append(&lead, message(user("TEAM"))).unwrap();
        store.append(&lead, message(costly("plan", 0.02))).unwrap();
        let entry = |seq: i64, at: i64, body: EntryBody| {
            json!({ "id": format!("w{seq}"), "parentId": null, "seq": seq, "createdAt": at, "body": body }).to_string()
        };
        let db = store.connection();
        db.execute_batch(
            "CREATE TABLE flock_entries (session_id TEXT NOT NULL, agent TEXT NOT NULL, seq INTEGER NOT NULL, entry TEXT NOT NULL,
                                         PRIMARY KEY (session_id, agent, seq))",
        )
        .unwrap();
        let rows = [
            ("Parser", 0, entry(0, 10, message(user("Write src/parse.rs")))),
            ("Parser", 1, entry(1, 20, message(costly("wrote it", 0.01)))),
            ("Docs", 0, entry(0, 30, message(costly("wrote the docs", 0.03)))),
            // Resumed from its own transcript: the same answer again.
            ("Docs", 1, entry(0, 30, message(costly("wrote the docs", 0.03)))),
        ];
        for (agent, seq, entry) in rows {
            db.execute("INSERT INTO flock_entries VALUES (?1, ?2, ?3, ?4)", rusqlite::params![&*lead, agent, seq, entry]).unwrap();
        }
        drop(db);

        let usage = store.usage_since(0).unwrap();
        let costs: Vec<f64> = usage.iter().map(|answer| answer.cost).collect();
        assert_eq!(costs, [0.01, 0.03, 0.02], "the agents' answers, each once, oldest first; then the lead's");
        assert!(usage.iter().all(|answer| answer.task.as_str() == &*lead && answer.cwd == "/work/todo"));
        assert!(usage.iter().all(|answer| answer.first_prompt.as_deref() == Some("TEAM")), "its agents' answers too: the lead's prompt");
        assert_eq!((usage[0].input, usage[0].output, usage[0].model.as_str()), (3000, 300, "claude-test"));
        assert_eq!(store.usage_since(25).unwrap().len(), 2, "since counts the agents' own times");
        let spent: f64 = store.spend_since(0).unwrap().iter().map(|(_, usd)| usd).sum();
        assert!((spent - 0.06).abs() < 1e-9, "{spent}");
    }

    #[test]
    fn rewind_moves_the_leaf_to_the_user_message_parent_and_branches() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        store.append(&s, message(user("first question"))).unwrap();
        store.append(&s, message(assistant("first answer"))).unwrap();
        store.append(&s, message(user("second question"))).unwrap();
        store.append(&s, message(assistant("second answer"))).unwrap();

        let users = store.user_messages_on_branch(&s).unwrap();
        assert_eq!(users.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>(), ["first question", "second question"]);

        // Rewind { user_index: 1 }: the leaf becomes that message's parent.
        let target = store.branch(&s).unwrap().into_iter().find(|e| e.id == users[1].0).unwrap();
        store.set_leaf(&s, target.parent_id.as_deref()).unwrap();
        assert_eq!(texts(&store, &s), ["first question", "first answer"]);

        // The next prompt starts a sibling branch; the old one is kept.
        let retry = store.append(&s, message(user("second question, rephrased"))).unwrap();
        assert_eq!(store.branch(&s).unwrap()[2].parent_id, target.parent_id);
        assert_eq!(texts(&store, &s), ["first question", "first answer", "second question, rephrased"]);
        store.set_leaf(&s, Some(&users[1].0)).unwrap();
        assert_eq!(texts(&store, &s), ["first question", "first answer", "second question"]);
        store.set_leaf(&s, Some(&retry)).unwrap();

        // Rewinding to the root user message empties the branch.
        store.set_leaf(&s, None).unwrap();
        assert!(store.branch(&s).unwrap().is_empty());
        assert!(store.user_messages_on_branch(&s).unwrap().is_empty());
        let root = store.append(&s, message(user("fresh start"))).unwrap();
        assert_eq!(store.branch(&s).unwrap()[0].id, root);
        assert_eq!(store.branch(&s).unwrap()[0].parent_id, None);

        // A leaf from another session is refused.
        let other = store.create(Path::new("/work")).unwrap().id;
        assert!(store.set_leaf(&other, Some(&root)).is_err());
    }

    #[test]
    fn the_leaf_survives_reopening() {
        let dir = TempDir::new();
        let (s, first) = {
            let store = SessionStore::open(dir.path()).unwrap();
            let s = store.create(Path::new("/work")).unwrap().id;
            let first = store.append(&s, message(user("kept"))).unwrap();
            store.append(&s, message(assistant("rewound away"))).unwrap();
            store.set_leaf(&s, Some(&first)).unwrap();
            (s, first)
        };
        let store = SessionStore::open(dir.path()).unwrap();
        assert_eq!(store.leaf(&s).unwrap(), Some(first));
        assert_eq!(texts(&store, &s), ["kept"]);
        assert_eq!(store.open_session(&s[..13]).unwrap().id, s);
    }

    /// Spending reads months of messages at every launch: the Agents board
    /// and the running agents need the shared connection meanwhile.
    #[test]
    fn whole_table_reads_leave_the_shared_connection_free() {
        let dir = TempDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let s = store.create(Path::new("/work")).unwrap().id;
        store.append(&s, message(user("first"))).unwrap();
        store.append(&s, message(assistant("answer"))).unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let shared = store.db();
            scope.spawn(|| {
                let chats = store.chats(10).unwrap().len();
                let usage = store.usage_since(0).unwrap().len();
                store.spend_since(0).unwrap();
                store.models_used("anthropic").unwrap();
                done.send((chats, usage)).unwrap();
            });
            let read = finished.recv_timeout(std::time::Duration::from_secs(10));
            // Before the assert: the thread ends either way.
            drop(shared);
            assert_eq!(read, Ok((1, 1)), "they read what was saved, without the shared connection");
        });
    }

    #[test]
    fn an_append_waits_for_another_connections_write_instead_of_failing() {
        let dir = TempDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let s = store.create(Path::new("/work")).unwrap().id;
        store.append(&s, message(user("first"))).unwrap();
        let (locked, wait_for_lock) = std::sync::mpsc::channel();
        let path = dir.path().join("dove.db");
        let other = std::thread::spawn(move || {
            let db = rusqlite::Connection::open(path).unwrap();
            db.execute_batch("BEGIN IMMEDIATE; UPDATE sessions SET updated_at = updated_at + 1").unwrap();
            locked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            db.execute_batch("COMMIT").unwrap();
        });
        wait_for_lock.recv().unwrap();
        // A deferred transaction read, then failed its write at once with "database is locked"
        // (SQLITE_BUSY while the other held the lock, SQLITE_BUSY_SNAPSHOT once it committed).
        store.append(&s, message(user("second"))).unwrap();
        other.join().unwrap();
        assert_eq!(texts(&store, &s), ["first", "second"]);
    }

    #[test]
    fn a_replaced_body_keeps_its_place_in_the_branch() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        let first = store.append(&s, message(user("look at this"))).unwrap();
        store.append(&s, message(assistant("seen"))).unwrap();
        store.replace_body(&s, &first, &message(user("look at this, smaller"))).unwrap();
        let branch = store.branch(&s).unwrap();
        assert_eq!(branch.len(), 2);
        assert_eq!(branch[0].id, first);
        assert_eq!(branch[0].body, message(user("look at this, smaller")));
        assert!(store.replace_body("elsewhere", &first, &message(user("x"))).is_err());
    }

    #[test]
    fn fork_copies_the_root_to_entry_path_with_new_ids() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        store.set_title(&s, "Original", false).unwrap();
        let u1 = store.append(&s, message(user("one"))).unwrap();
        store.append(&s, message(assistant("two"))).unwrap();
        let u2 = store.append(&s, message(user("three"))).unwrap();
        store
            .append(&s, EntryBody::Compaction { summary: "did one and two".into(), first_kept_entry_id: u2.clone(), tokens_before: 10 })
            .unwrap();
        let after = store.append(&s, message(assistant("four"))).unwrap();
        store.append(&s, message(user("five"))).unwrap();

        let fork = store.fork(&s, &after).unwrap();
        assert_eq!(fork.parent_session.as_deref(), Some(&*s));
        assert_eq!(fork.cwd, Path::new("/work"));
        assert_eq!(fork.title.as_deref(), Some("Original"));
        let copied = store.branch(&fork.id).unwrap();
        assert_eq!(copied.len(), 5);
        assert_eq!(fork.leaf.as_ref(), Some(&copied[4].id));
        let original_ids = [&u1, &u2, &after];
        assert!(copied.iter().all(|entry| !original_ids.contains(&&entry.id)));
        // The compaction points at the copy of its first kept entry.
        let EntryBody::Compaction { first_kept_entry_id, .. } = &copied[3].body else { panic!("not a compaction") };
        assert_eq!(first_kept_entry_id, &copied[2].id);
        assert_eq!(store.context(&fork.id).unwrap().messages.len(), 3);
        assert_eq!(texts(&store, &fork.id)[1..], ["three", "four"]);

        // The source is untouched, and both are listed.
        assert_eq!(store.branch(&s).unwrap().len(), 6);
        assert_eq!(store.list_recent(Path::new("/work"), 10).unwrap().len(), 2);
        assert!(store.fork(&s, "no-such-entry").is_err());
        // Appending to the fork never touches the source.
        store.append(&fork.id, message(user("fork only"))).unwrap();
        assert_eq!(store.branch(&s).unwrap().len(), 6);
        assert_eq!(store.search("fork", 10).unwrap().len(), 1);
    }

    #[test]
    fn fork_side_thread_anchors_siblings_to_root_and_promotes_cleanly() {
        let store = memory();
        let root = store.create(Path::new("/work")).unwrap().id;
        store.set_title(&root, "gutter debounce", false).unwrap();
        store.set_approval_mode(&root, Some("yolo")).unwrap();
        store.add_grant(&root, "bash").unwrap();
        store.append(&root, message(user("debounce gutter"))).unwrap();
        store.append(&root, message(assistant("adding 120ms debounce"))).unwrap();
        store.append(&root, message(user("add test"))).unwrap();
        store.append(&root, message(assistant("working on it"))).unwrap();

        // First /btw off root: untitled, unpromoted, 4 inherited messages,
        // anchored to root, inheriting approval mode and session grants.
        let (btw1, rec1) = store.fork_side_thread(&root).unwrap();
        assert_eq!(btw1.parent_session.as_deref(), Some(&*root));
        assert_eq!(btw1.title, None, "side thread titles itself from its own /btw prompt");
        assert_eq!(rec1.root_session_id.as_deref(), Some(&*root));
        assert_eq!(rec1.forked_messages, 4);
        assert_eq!(rec1.forked_entry_id, btw1.leaf);
        assert!(rec1.is_unpromoted());
        assert_eq!(rec1.promoted_at, None);
        assert_eq!(store.approval_mode(&btw1.id).unwrap().as_deref(), Some("yolo"));
        assert_eq!(store.grants(&btw1.id).unwrap(), vec!["bash"]);

        // Add a /btw exchange to btw1, then run /btw again *inside* btw1:
        // copies btw1's 6 messages, but anchors parent_session & root_session_id
        // 1-hop to the root main task so siblings stay flat.
        store.append(&btw1.id, message(user("why IMMEDIATE?"))).unwrap();
        store.append(&btw1.id, message(assistant("avoids BUSY_SNAPSHOT"))).unwrap();
        let (btw2, rec2) = store.fork_side_thread(&btw1.id).unwrap();
        assert_eq!(btw2.parent_session.as_deref(), Some(&*root), "nested /btw anchors 1-hop to root");
        assert_eq!(rec2.root_session_id.as_deref(), Some(&*root));
        assert_eq!(rec2.forked_messages, 6);
        assert!(rec2.is_unpromoted());
        assert_eq!(store.approval_mode(&btw2.id).unwrap().as_deref(), Some("yolo"));
        assert_eq!(store.grants(&btw2.id).unwrap(), vec!["bash"]);
        assert_eq!(store.branch(&root).unwrap().len(), 4, "root transcript untouched");

        let active = store.side_threads_of(&root).unwrap();
        assert_eq!(active.len(), 2);

        // Promote btw1: promoted_at is set, parent tether is cleared, and it
        // leaves unpromoted side_threads_of.
        assert!(store.promote_side_thread(&btw1.id).unwrap());
        assert!(!store.promote_side_thread(&btw1.id).unwrap(), "second promote is a no-op");
        let after_promote = store.side_thread(&btw1.id).unwrap().unwrap();
        assert!(!after_promote.is_unpromoted());
        assert!(after_promote.promoted_at.is_some());
        assert_eq!(after_promote.root_session_id, None, "promotion detaches root_session_id");
        assert_eq!(store.open_session(&btw1.id).unwrap().parent_session, None, "promotion detaches parent_session_id");
        let remaining = store.side_threads_of(&root).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].session_id, btw2.id);

        // Deleting root keeps forked copies intact (ON DELETE SET NULL).
        store.delete(&root).unwrap();
        assert_eq!(store.branch(&btw2.id).unwrap().len(), 6);
        assert_eq!(store.side_thread(&btw2.id).unwrap().unwrap().root_session_id, None);
    }

    #[test]
    fn promoted_side_thread_is_a_standalone_root_for_new_btw_and_spending() {
        let store = memory();
        let task1 = store.create(Path::new("/work")).unwrap().id;
        store.set_title(&task1, "main task", false).unwrap();
        store.append(&task1, message(user("main question"))).unwrap();
        store.append(&task1, message(assistant("main answer"))).unwrap();

        // Fork task1 into btw1, then promote btw1 into standalone task2.
        let (task2, rec1) = store.fork_side_thread(&task1).unwrap();
        assert_eq!(rec1.root_session_id.as_deref(), Some(&*task1));
        assert!(store.promote_side_thread(&task2.id).unwrap());

        // Add task2's own exchange (with usage cost) and verify Spending
        // attributes it to task2, not task1.
        store.append(&task2.id, message(user("task2 prompt"))).unwrap();
        let mut task2_reply = assistant("task2 answer");
        if let dove_llm::Message::Assistant(msg) = &mut task2_reply {
            msg.provider = "anthropic".into();
            msg.model = "claude".into();
            msg.usage.input = 100;
            msg.usage.output = 50;
            msg.usage.cost.total = 0.05;
        }
        store.append(&task2.id, message(task2_reply)).unwrap();
        let usage = store.usage_since(0).unwrap();
        let task2_usage = usage.iter().find(|u| u.task == *task2.id);
        assert!(task2_usage.is_some(), "promoted task's own spend must attribute to task2, got {usage:?}");

        // Forking /btw from promoted task2 must anchor to task2, NOT task1.
        let (btw_of_task2, rec_of_task2) = store.fork_side_thread(&task2.id).unwrap();
        assert_eq!(btw_of_task2.parent_session.as_deref(), Some(&*task2.id), "/btw on promoted task2 must parent to task2");
        assert_eq!(rec_of_task2.root_session_id.as_deref(), Some(&*task2.id), "/btw on promoted task2 must anchor to task2");
        assert!(store.side_threads_of(&task1).unwrap().is_empty(), "task1 must not inherit task2's /btw threads");
        let task2_sides = store.side_threads_of(&task2.id).unwrap();
        assert_eq!(task2_sides.len(), 1);
        assert_eq!(task2_sides[0].session_id, btw_of_task2.id);

        // Nested /btw inside btw_of_task2 must stay 1-hop under task2 (not task1).
        let (btw_nested, rec_nested) = store.fork_side_thread(&btw_of_task2.id).unwrap();
        assert_eq!(btw_nested.parent_session.as_deref(), Some(&*task2.id));
        assert_eq!(rec_nested.root_session_id.as_deref(), Some(&*task2.id));
        assert_eq!(store.side_threads_of(&task2.id).unwrap().len(), 2);

        // Backwards compatibility: even an already-promoted DB row whose
        // root_session_id was not cleared before this fix must anchor to task2.
        store.db().execute("UPDATE session_side_threads SET root_session_id = ?2 WHERE session_id = ?1", [&*task2.id, &*task1]).unwrap();
        let (btw_legacy, rec_legacy) = store.fork_side_thread(&task2.id).unwrap();
        assert_eq!(btw_legacy.parent_session.as_deref(), Some(&*task2.id));
        assert_eq!(rec_legacy.root_session_id.as_deref(), Some(&*task2.id));
    }

    #[test]
    fn context_rebuilds_after_compaction_with_model_and_thinking() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        store.append(&s, EntryBody::ModelChange { model: "anthropic/claude-opus".into() }).unwrap();
        store.append(&s, EntryBody::ThinkingLevelChange { level: Some(Effort::High) }).unwrap();
        store.append(&s, message(user("old request"))).unwrap();
        store.append(&s, message(assistant("old answer"))).unwrap();
        let kept = store.append(&s, message(user("recent request"))).unwrap();
        store
            .append(
                &s,
                message(assistant_with(
                    vec![tool_call("c1", "read", json!({"path": "src/lib.rs"}))],
                    dove_llm::StopReason::ToolUse,
                    Default::default(),
                )),
            )
            .unwrap();
        store.append(&s, message(tool_result("c1", "fn main() {}"))).unwrap();
        store
            .append(&s, EntryBody::Compaction { summary: "SUMMARY-OF-OLD".into(), first_kept_entry_id: kept, tokens_before: 1_000 })
            .unwrap();
        store.append(&s, EntryBody::ThinkingLevelChange { level: None }).unwrap();
        store.append(&s, message(user("after compaction"))).unwrap();

        let context = store.context(&s).unwrap();
        assert_eq!(context.model.as_deref(), Some("anthropic/claude-opus"));
        assert_eq!(context.effort, None);
        let texts: Vec<String> = context.messages.iter().map(text_of).collect();
        assert_eq!(texts.len(), 5);
        assert!(texts[0].contains("SUMMARY-OF-OLD"), "{}", texts[0]);
        assert_eq!(texts[1..], ["recent request", "", "fn main() {}", "after compaction"]);
        assert!(!texts.iter().any(|t| t.contains("old request")));
    }

    /// A request is rebuilt from the entries it sends, not from the whole
    /// chat; it comes out as the whole branch would have it.
    #[test]
    fn context_reads_only_what_a_compacted_chat_sends() {
        let same = |store: &SessionStore, s: &str| {
            let context = store.context(s).unwrap();
            assert_eq!(context, build_context(&store.branch(s).unwrap()));
            context
        };
        let compaction =
            |kept: &str| EntryBody::Compaction { summary: "SUMMARY".into(), first_kept_entry_id: kept.into(), tokens_before: 9 };
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        assert_eq!(same(&store, &s).messages.len(), 0);
        let first = store.append(&s, message(user("old request"))).unwrap();
        store.append(&s, message(assistant("old answer"))).unwrap();
        let kept = store.append(&s, message(user("recent request"))).unwrap();
        assert_eq!(same(&store, &s).messages.len(), 3);

        // No model was chosen: the replaced reply's, the only one, is in force.
        store.append(&s, compaction(&kept)).unwrap();
        assert_eq!(same(&store, &s).model.as_deref(), Some("anthropic/claude-test"));
        store.append(&s, EntryBody::ModelChange { model: "openai/new".into() }).unwrap();
        store.append(&s, EntryBody::ThinkingLevelChange { level: Some(Effort::High) }).unwrap();
        let later = store.append(&s, message(user("later"))).unwrap();
        store.append(&s, compaction(&later)).unwrap();
        let context = same(&store, &s);
        assert_eq!((context.model.as_deref(), context.effort), (Some("openai/new"), Some(Effort::High)));
        assert_eq!(context.messages.len(), 2);

        // Another branch's entries stay out, and so does a first kept entry
        // that isn't on this one.
        store.set_leaf(&s, Some(&first)).unwrap();
        store.append(&s, message(assistant("another answer"))).unwrap();
        assert_eq!(same(&store, &s).messages.len(), 2);
        store.append(&s, compaction(&later)).unwrap();
        assert_eq!(same(&store, &s).messages.len(), 1);

        // What the summary replaced isn't read: it could be anything.
        store.db().execute("UPDATE entries SET body = '{}' WHERE id = ?1", [&*first]).unwrap();
        assert_eq!(store.context(&s).unwrap().messages.len(), 1);
        assert!(store.branch(&s).is_err());
    }

    #[test]
    fn full_text_search_finds_message_text() {
        let store = memory();
        let a = store.create(Path::new("/work/a")).unwrap().id;
        let b = store.create(Path::new("/work/b")).unwrap().id;
        store.append(&a, message(user("Port the hashline edit tool to Rust"))).unwrap();
        let hit = store.append(&a, message(assistant("The hashline tags use xxh32 over normalized text"))).unwrap();
        store.append(&b, message(user("Fix the SSE parser"))).unwrap();
        store.append(&b, message(tool_result("c", "hashline output never indexed"))).unwrap();

        let hits = store.search("xxh32 normal", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry_id, hit);
        assert_eq!(hits[0].session.id, a);
        assert!(hits[0].snippet.contains("xxh32"), "{}", hits[0].snippet);

        let hashline = store.search("hashline", 10).unwrap();
        assert_eq!(hashline.len(), 2, "tool results are not indexed");
        assert!(hashline.iter().all(|hit| hit.session.id == a));
        assert_eq!(store.search("hashline", 1).unwrap().len(), 1);
        assert_eq!(store.search("sse", 10).unwrap()[0].session.id, b);
        // FTS syntax in the query is literal, not an error.
        assert!(store.search("\"unbalanced AND (", 10).unwrap().is_empty());
        assert!(store.search("NOT", 10).unwrap().is_empty());
        assert!(store.search("   ", 10).unwrap().is_empty());
    }

    #[test]
    fn titles_and_recent_listing() {
        let store = memory();
        let cwd = Path::new("/work/dove/");
        let empty = store.create(cwd).unwrap().id;
        let older = store.create(cwd).unwrap().id;
        let newer = store.create(Path::new("/work/dove")).unwrap().id;
        let elsewhere = store.create(Path::new("/work/other")).unwrap().id;
        store.append(&older, message(user("a"))).unwrap();
        store.append(&elsewhere, message(user("b"))).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        store.append(&newer, message(user("c"))).unwrap();

        let recent: Vec<_> = store.list_recent(cwd, 10).unwrap().into_iter().map(|info| info.id).collect();
        assert_eq!(recent, [newer.clone(), older.clone()]);
        assert!(!recent.contains(&empty));
        assert_eq!(store.list_recent(cwd, 1).unwrap().len(), 1);

        store.set_title(&older, "Generated title", true).unwrap();
        assert_eq!(store.open_session(&older).unwrap().title.as_deref(), Some("Generated title"));
        store.set_title(&older, "My title", false).unwrap();
        assert!(!store.set_title(&older, "Another generated title", true).unwrap(), "yours stays");
        let info = store.open_session(&older).unwrap();
        assert_eq!((info.title.as_deref(), info.title_auto), (Some("My title"), false));
        store.set_title(&older, "", false).unwrap();
        assert_eq!(store.open_session(&older).unwrap().title, None);
        store.set_title(&older, "Generated again", true).unwrap();
        assert_eq!(store.open_session(&older).unwrap().title.as_deref(), Some("Generated again"));
        assert!(store.open_session("ffffffff").is_err());
    }

    use dove_agent_model::ChosenBy;
    use rusqlite::Connection;
    use uuid::Uuid;

    fn flow(name: &str, rev: u32) -> dove_flow::Flow {
        let mut flow = dove_flow::default_flow(&[], false);
        flow.id = dove_flow::FlowId::new("0193c2e4-0000-7000-8000-000000000001");
        flow.name = name.to_owned();
        flow.rev = rev;
        flow
    }

    #[test]
    fn a_chat_keeps_the_approval_mode_it_runs_on() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        assert_eq!(store.approval_mode(&s).unwrap(), None, "a chat from before modes were kept");
        store.set_approval_mode(&s, Some("write")).unwrap();
        store.set_approval_mode(&s, Some("yolo")).unwrap();
        assert_eq!(store.approval_mode(&s).unwrap().as_deref(), Some("yolo"));
        let first = store.append(&s, message(user("one"))).unwrap();
        let fork = store.fork(&s, &first).unwrap().id;
        assert_eq!(store.approval_mode(&fork).unwrap().as_deref(), Some("yolo"), "a fork runs on its source's mode");
        store.set_approval_mode(&fork, None).unwrap();
        assert_eq!(store.approval_mode(&fork).unwrap(), None);
        assert_eq!(store.approval_mode(&s).unwrap().as_deref(), Some("yolo"));
        store.delete(&s).unwrap();
        let left: i64 = store.db().query_row("SELECT COUNT(*) FROM session_modes", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0, "a deleted chat's mode goes with it");
    }

    /// "Any command, for this task only" is the chat's, not the process's:
    /// reopened after a quit, it still allows it.
    #[test]
    fn a_chat_keeps_what_it_allowed_for_the_task() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        let other = store.create(Path::new("/work")).unwrap().id;
        assert!(store.grants(&s).unwrap().is_empty());
        store.add_grant(&s, "bash").unwrap();
        store.add_grant(&s, "bash").unwrap();
        store.add_grant(&s, "edit").unwrap();
        assert_eq!(store.grants(&s).unwrap(), ["bash", "edit"]);
        assert!(store.grants(&other).unwrap().is_empty(), "another chat asks for itself");
        store.delete(&s).unwrap();
        let left: i64 = store.db().query_row("SELECT COUNT(*) FROM session_grants", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0, "a deleted chat's grants go with it");
    }

    #[test]
    fn a_chat_keeps_the_flow_it_runs_and_its_runs() {
        let store = memory();
        let s = store.create(Path::new("/work")).unwrap().id;
        assert_eq!(store.session_flow(&s).unwrap(), None, "a chat from before flows");
        store.set_session_flow(&s, &flow("Reviewer", 3), ChosenBy::Project).unwrap();
        store.set_session_flow(&s, &flow("Reviewer", 4), ChosenBy::Chat).unwrap();
        let (kept, chosen_by) = store.session_flow(&s).unwrap().unwrap();
        assert_eq!((kept, chosen_by), (flow("Reviewer", 4), ChosenBy::Chat));
        let first = store.append(&s, message(user("one"))).unwrap();
        let fork = store.fork(&s, &first).unwrap().id;
        assert_eq!(store.session_flow(&fork).unwrap().unwrap().0, flow("Reviewer", 4), "a fork runs its source's flow");

        store.flow_run_started(&s, "run-1", "prompt", 10).unwrap();
        store.flow_run_nodes("run-1", r#"{"lead":"Done"}"#).unwrap();
        store.flow_run_spent("run-1", 0.1).unwrap();
        let cost = |run: &str| -> f64 {
            store.db().query_row("SELECT cost_usd FROM flow_runs WHERE run_id = ?1", [run], |row| row.get(0)).unwrap()
        };
        assert_eq!(cost("run-1"), 0.1, "spent while it runs, before any end");
        store.flow_run_finished("run-1", 20, "success", 0.25).unwrap();
        store.flow_run_spent("run-1", 0.3).unwrap();
        assert_eq!(cost("run-1"), 0.25, "an ended run keeps its end's cost");
        store.flow_run_started(&s, "run-2", "prompt", 30).unwrap();
        let saved = |run: &str, nodes: &str, outcome: Option<&str>, duration_ms: u64, cost_usd: f64| SavedRun {
            run: run.to_owned(),
            nodes: nodes.to_owned(),
            outcome: outcome.map(str::to_owned),
            duration_ms,
            cost_usd,
            started_at: 30,
            base: None,
            files: None,
        };
        assert_eq!(store.last_flow_run(&s).unwrap(), Some(saved("run-2", "{}", None, 0, 0.)));
        // The tree its change is measured from comes back with it.
        store.flow_run_base("run-2", "4b825dc642cb6eb9a060e54bf8d69288fbee4904").unwrap();
        let base = store.last_flow_run(&s).unwrap().and_then(|run| run.base);
        assert_eq!(base.as_deref(), Some("4b825dc642cb6eb9a060e54bf8d69288fbee4904"));
        // And what it changed, as the lead's turns measured it.
        store.flow_run_changed("run-2", 3).unwrap();
        store.flow_run_changed("run-2", 10).unwrap();
        assert_eq!(store.last_flow_run(&s).unwrap().and_then(|run| run.files), Some(10), "the latest count");
        let saved = |run: &str, nodes: &str, outcome: Option<&str>, duration_ms: u64, cost_usd: f64| SavedRun {
            base: base.clone(),
            files: Some(10),
            ..saved(run, nodes, outcome, duration_ms, cost_usd)
        };
        assert_eq!(store.last_flow_run(&fork).unwrap(), None);
        // A stopped run reads back stopped, with how long it ran.
        store.flow_run_nodes("run-2", r#"{"lead":{"Failed":"Aborted."}}"#).unwrap();
        store.flow_run_finished("run-2", 75, "stopped", 0.04).unwrap();
        assert_eq!(store.last_flow_run(&s).unwrap(), Some(saved("run-2", r#"{"lead":{"Failed":"Aborted."}}"#, Some("stopped"), 45, 0.04)));

        store.delete(&s).unwrap();
        let db = store.db();
        let left: i64 = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM session_flows WHERE session_id = ?1) + (SELECT COUNT(*) FROM flow_runs)",
                [&*s],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0, "a deleted chat's flow and runs go with it");
    }

    #[test]
    fn an_old_file_gets_the_flow_tables_and_old_builds_still_open_it() {
        let dir = std::env::temp_dir().join(format!("dove-store-v1-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let db = Connection::open(dir.join("dove.db")).unwrap();
            let v1 = SCHEMA.split("CREATE TABLE IF NOT EXISTS session_flows").next().unwrap();
            db.execute_batch(v1).unwrap();
            db.pragma_update(None, "user_version", 1).unwrap();
            db.execute("INSERT INTO sessions (id, cwd, created_at, updated_at) VALUES ('old', '/work', 1, 1)", []).unwrap();
        }
        let store = SessionStore::open(&dir).unwrap();
        // 0.1.3 refuses a file whose user_version is above 1.
        let version: i64 = store.db().pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
        assert_eq!(version, 1, "an older dove still opens the file");
        assert_eq!(store.session_flow("old").unwrap(), None);
        store.set_session_flow("old", &flow("Solo", 1), ChosenBy::Default).unwrap();
        assert_eq!(store.session_flow("old").unwrap().unwrap().1, ChosenBy::Default);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A retried attempt and a one-shot action are paid replies no
    /// conversation keeps: they count where Spending reads, the attempt
    /// for its task, the action as a task of its own.
    #[test]
    fn replies_kept_aside_count_in_spending() {
        use dove_llm::{Content, Cost, Message, StopReason, Usage};
        let costly = |text: &str, total: f64| {
            let usage = Usage { input: 100, output: 20, cost: Cost { total, ..Cost::default() }, ..Usage::default() };
            assistant_with(vec![Content::Text { text: text.into(), text_signature: None }], StopReason::Stop, usage)
        };
        let store = memory();
        let s = store.create(Path::new("/work/dove")).unwrap().id;
        store.append(&s, message(costly("kept", 0.5))).unwrap();
        let Message::Assistant(retried) = costly("overloaded", 0.25) else { unreachable!() };
        store.record_aside(Some(&s), "retry", &retried).unwrap();
        let Message::Assistant(suggested) = costly("fn main", 0.01) else { unreachable!() };
        store.record_aside(None, "AI suggestions", &suggested).unwrap();
        let usage = store.usage_since(0).unwrap();
        let mut rows: Vec<(&str, &str, Option<&str>, f64)> =
            usage.iter().map(|answer| (answer.task.as_str(), answer.cwd.as_str(), answer.title.as_deref(), answer.cost)).collect();
        rows.sort_by(|a, b| b.3.total_cmp(&a.3));
        assert_eq!(
            rows,
            [(&*s, "/work/dove", None, 0.5), (&*s, "/work/dove", None, 0.25), ("AI suggestions", "", Some("AI suggestions"), 0.01)]
        );
        let spent: f64 = store.spend_since(0).unwrap().iter().map(|(_, usd)| usd).sum();
        assert!((spent - 0.76).abs() < 1e-9, "{spent}");
        store.delete(&s).unwrap();
        assert_eq!(store.usage_since(0).unwrap().len(), 1, "a deleted chat's attempts go with it");
    }

    #[test]
    fn imported_session_excludes_imported_usage_but_counts_local_continuation_and_protects_diverged() {
        use std::path::PathBuf;

        use super::{ImportMode, ImportOutcome, ImportSessionSpec, ImportedEntry};
        use dove_llm::{Cost, StopReason, Usage};

        let store = memory();
        let paid = Usage {
            input: 1000,
            output: 200,
            cost: Cost { input: 0.05, output: 0.05, total: 0.10, ..Cost::default() },
            ..Usage::default()
        };
        let mut spec = ImportSessionSpec {
            source: "pi".into(),
            source_id: "pi-1".into(),
            source_path: None,
            cwd: PathBuf::from("/work/proj"),
            title: Some("Old pi chat".into()),
            title_auto: true,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_005_000,
            fingerprint: "fp-v1".into(),
            entries: vec![
                ImportedEntry { id: "e1".into(), parent_id: None, created_at: 1_700_000_000_000, body: message(user("old prompt")) },
                ImportedEntry {
                    id: "e2".into(),
                    parent_id: Some("e1".into()),
                    created_at: 1_700_000_001_000,
                    body: message(assistant_with(
                        vec![dove_llm::Content::Text { text: "old answer".into(), text_signature: None }],
                        StopReason::Stop,
                        paid.clone(),
                    )),
                },
            ],
            leaf_id: Some("e2".into()),
            approval_mode: None,
            exclude_imported_usage: true,
            preferred_session_id: None,
        };

        let ImportOutcome::Imported { session_id } = store.import_session(&spec, ImportMode::UpdateIfChanged).unwrap() else {
            panic!("expected Imported");
        };
        assert!(store.spend_since(0).unwrap().is_empty());
        assert!(store.usage_since(0).unwrap().is_empty());
        let chats = store.chats(10).unwrap();
        assert_eq!(chats[0].source.as_deref(), Some("pi"));

        spec.fingerprint = "fp-v2".into();
        spec.entries.push(ImportedEntry {
            id: "e3".into(),
            parent_id: Some("e2".into()),
            created_at: 1_700_000_002_000,
            body: message(user("second external prompt")),
        });
        spec.leaf_id = Some("e3".into());
        assert_eq!(
            store.import_session(&spec, ImportMode::UpdateIfChanged).unwrap(),
            ImportOutcome::Updated { session_id: session_id.clone() }
        );
        assert_eq!(store.branch(&session_id).unwrap().len(), 3);

        store
            .append(
                &session_id,
                message(assistant_with(
                    vec![dove_llm::Content::Text { text: "new dove reply".into(), text_signature: None }],
                    StopReason::Stop,
                    paid,
                )),
            )
            .unwrap();
        let spend = store.spend_since(0).unwrap();
        assert_eq!(spend.len(), 1);
        assert!((spend[0].1 - 0.10).abs() < 1e-6, "only the new Dove turn counts toward spend");

        spec.fingerprint = "fp-v3".into();
        assert_eq!(
            store.import_session(&spec, ImportMode::UpdateIfChanged).unwrap(),
            ImportOutcome::Diverged { session_id: session_id.clone() }
        );
        let ImportOutcome::Imported { session_id: copy_id } = store.import_session(&spec, ImportMode::ImportCopy).unwrap() else {
            panic!("expected copy import");
        };
        assert_ne!(copy_id, session_id);
    }

    #[test]
    fn fast_queries_handle_recent_first_prompt_and_interrupted_turns() {
        use dove_llm::{Content, Message, UserMessage};
        use serde_json::Value;

        use crate::session::context;

        let store = memory();
        let cwd = Path::new("/project");

        // Missing session returns false instead of failing.
        assert!(!store.is_turn_interrupted("nonexistent").unwrap());
        assert!(store.first_prompt_of("nonexistent").unwrap().is_none());
        assert!(store.interrupted_agent_sessions().unwrap().is_empty());

        // Empty session is excluded from list_all_recent.
        let empty = store.create(cwd).unwrap().id;
        assert!(store.list_all_recent(10).unwrap().is_empty());
        assert!(!store.is_turn_interrupted(&empty).unwrap());

        // Finished turn: TURN_START -> User -> TURN_END.
        let done = store.create(cwd).unwrap().id;
        store.append(&done, EntryBody::Custom { custom_type: context::TURN_START.into(), data: Value::Null }).unwrap();
        store
            .append(
                &done,
                EntryBody::Message {
                    message: Message::User(UserMessage {
                        content: vec![
                            Content::Text { text: format!("{}digest", crate::prompt::digest::OPEN), text_signature: None },
                            Content::Text { text: "real first prompt".into(), text_signature: None },
                        ],
                        timestamp: 0,
                    }),
                },
            )
            .unwrap();
        store.append(&done, EntryBody::Custom { custom_type: context::TURN_END.into(), data: Value::Null }).unwrap();
        assert!(!store.is_turn_interrupted(&done).unwrap());
        assert_eq!(store.first_prompt_of(&done).unwrap().as_deref(), Some("real first prompt"));

        // Interrupted turn: TURN_START -> User (no TURN_END).
        let cut = store.create(cwd).unwrap().id;
        store.append(&cut, EntryBody::Custom { custom_type: context::TURN_START.into(), data: Value::Null }).unwrap();
        store.append(&cut, message(user("cut off mid-turn"))).unwrap();
        assert!(store.is_turn_interrupted(&cut).unwrap());

        let recent = store.list_all_recent(10).unwrap();
        assert_eq!(recent.len(), 2);
        assert!(recent.iter().any(|s| s.id == done));
        assert!(recent.iter().any(|s| s.id == cut));
    }

    #[test]
    fn import_session_rejects_unsafe_preferred_session_ids_and_allocates_safe_ids() {
        use super::{ImportMode, ImportOutcome, ImportSessionSpec, ImportedEntry};

        let store = memory();
        for (i, bad_id) in
            ["../../canary", "../escape", "foo/bar", r"foo\bar", "..", ".", "C:foo", "bad\0id", "bad\nid"].into_iter().enumerate()
        {
            let spec = ImportSessionSpec {
                source: "dove".into(),
                source_id: format!("bad-{i}"),
                source_path: None,
                cwd: std::path::PathBuf::from("/work/proj"),
                title: Some("Crafted".into()),
                title_auto: true,
                created_at: 1_700_000_000_000,
                updated_at: 1_700_000_001_000,
                fingerprint: format!("fp-{i}"),
                entries: vec![ImportedEntry {
                    id: "e1".into(),
                    parent_id: None,
                    created_at: 1_700_000_000_000,
                    body: message(user("hello")),
                }],
                leaf_id: Some("e1".into()),
                approval_mode: None,
                exclude_imported_usage: false,
                preferred_session_id: Some(bad_id.into()),
            };
            let ImportOutcome::Imported { session_id } = store.import_session(&spec, ImportMode::SkipExisting).unwrap() else {
                panic!("expected Imported for {bad_id:?}");
            };
            assert_ne!(&*session_id, bad_id);
            assert!(crate::tools::util::is_safe_session_id(&session_id), "unsafe session id assigned: {session_id:?}");
        }
    }
}
