//! Flock's coordination bus: how the agents of a run (the session root and
//! every subagent it spawns) talk and divide the work. An in-process
//! mailbox per agent, plus conversations, briefings, questions, a shared
//! task board, presence and handoffs, all local.
//!
//! - **Members.** Every live agent joins the process-global [`Hub`] with a
//!   name unique in its run (roots are unique across runs: `Flock`,
//!   `Flock-2`, ...), its role, its parent and its model. A subagent that
//!   yields leaves; it stays listed as `done`, and messages to it fail.
//! - **Conversations.** `#flock` (everyone in the run), team channels
//!   (`#<name>`, created by a lead or the orchestrator), direct messages
//!   (names, `@parent`, `@children`, `@<role>`) and threads (`reply_to`).
//! - **Delivery.** A message is stored in SQLite (`messages`, with one
//!   `message_recipients` row per recipient carrying `delivered_at`,
//!   `read_at` and `acked_at`), queued in the recipient's mailbox (capped at
//!   [`MAILBOX_CAP`]) and the recipient is pinged. A busy agent gets a short
//!   briefing digest of its new messages at its next step boundary (marked
//!   delivered); an idle root is woken with a turn unless its wake flag is
//!   off; a pending `inbox` or `ask_agent` wait takes it directly.
//! - **Questions.** `ask_agent` blocks (with a timeout) until the target
//!   `answer`s; a late answer arrives like any message.
//! - **Results.** A finishing worker sends its parent its whole report
//!   (kind `result`) and leaves; briefings show a summary of it.
//!   `wait_agents` blocks until the awaited workers finish or other mail
//!   arrives, and returns the results and the mail. Mail holds it a moment
//!   longer, so that messages arriving together are read together; a
//!   question or a handoff ends it at once.
//! - **Board.** A per-run task list (`T-n`, open → claimed → done/dropped):
//!   a claim is exclusive and one agent holds one claim at a time.
//! - **Flock flows.** A user's flow says who may talk: parents and children
//!   always, other agents only over its can-talk wires (copies of one node
//!   through a loop on it). Recipients outside the run's [`TalkPolicy`] are
//!   refused, and rosters list only reachable agents. The user, writing as
//!   the lead, is never filtered; the built-in flow (no policy) is open.
//! - **Other tasks.** Sessions working in one project (`neighbors`) hear of
//!   each other: a lead at the start of its turn, and whoever changes a file
//!   another working task changed. Those of another dove process are read
//!   from the database, and can't be messaged.
//!
//! The UI sees `Event::AgentMessage` and `Event::TaskBoard` on the session
//! of every run involved.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dove_agent_model::{BoardTask, Event, FlowEvent, MessageKind, Pulse, TaskState};
use dove_llm::{AbortSignal, Content, Message, ToolResultMessage};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::neighbors::{Distant, Place, Posting, Work};
use crate::{
    agent_loop::{Emit, now_ms},
    flow::{Kin, NodePath, RunId, TalkPolicy},
    session::{
        Entry, EntryBody, SessionStore,
        owner::{self, Holder},
    },
    team::wire::{AgentInfo, MAX_ASK_CHAIN, canonical_agent_id},
    tools::util::canonical_key,
};

/// Live status of a worker inside a parent run, used to keep a `/btw` side
/// thread up to date with its main task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParentWorkerSnapshot {
    pub name: Arc<str>,
    pub role: Arc<str>,
    pub status: &'static str,
    pub live: bool,
    pub files: Vec<String>,
}

/// Live snapshot of a `/btw` side thread's parent main task on the bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParentLiveSnapshot {
    pub lead_name: Arc<str>,
    pub status: &'static str,
    pub ask: String,
    pub now: String,
    pub files: Vec<String>,
    pub workers: Vec<ParentWorkerSnapshot>,
}

/// Undelivered messages kept per agent; the oldest go first beyond it (they
/// stay unread in the database, for `inbox`).
pub(crate) const MAILBOX_CAP: usize = 100;
/// A briefing's size budget, about 1.5k tokens.
pub(crate) const BRIEFING_CHARS: usize = 6000;
/// Other tasks of the project described at once; the rest go by name only.
const NEIGHBORS_SHOWN: usize = 6;
/// Changed files named at once, of an agent or a task.
const FILES_SHOWN: usize = 8;
/// One message's excerpt in a briefing.
const BRIEFING_ITEM_CHARS: usize = 700;
/// A result's inline budget in a briefing when it fits cleanly (eliminates an
/// extra `inbox` round-trip while staying well inside [`BRIEFING_CHARS`]).
const RESULT_INLINE_BRIEFING_CHARS: usize = 2_800;
/// A result's short summary when many results compete for the briefing budget.
const RESULT_SUMMARY_CHARS: usize = 300;
/// Where what everyone in a run must know is recorded ([`Member::take_brief`]).
pub(crate) const BRIEF: &str = "#brief";
/// Longest part of the user's request an agent starts with.
const ASK_CHARS: usize = 600;
/// The channel of everyone in a run.
pub(crate) const FLOCK_CHANNEL: &str = "#flock";
/// The name roots take (`Flock`, `Flock-2`, ...).
const ROOT_NAME: &str = "Flock";
/// How often waits look at the abort signal.
const POLL: Duration = Duration::from_millis(50);
/// How long after its first message `wait_agents` goes on, for more to
/// come: agents that finish together write together, and every return costs
/// the waiting agent a request.
const LINGER: Duration = Duration::from_secs(2);
/// How long an unanswered incoming remote question's `ask_chain` is retained
/// for transitive cycle detection (matches `MAX_ASK_WAIT_SECS`).
const ASK_CHAIN_TTL: Duration = Duration::from_secs(300);
/// Previous proxy names kept across mid-session handle renames so in-flight
/// answers still find the renamed seat.
const MAX_PRIOR_NAMES: usize = 8;

/// Pings an agent's thread that mail arrived.
pub(crate) type Notify = Arc<dyn Fn() + Send + Sync>;

/// A message for a teammate's agent, handed to its proxy seat's relay.
pub(crate) struct Outgoing<'a> {
    /// Its id here.
    pub id: i64,
    /// The sending agent's wire name here (`Flock`, `Worker1`, or `Flock-2/Worker1`).
    pub from: &'a str,
    pub kind: MessageKind,
    pub body: &'a str,
    pub reply_to: Option<i64>,
    /// Canonical `<peer_id>/<agent>` identities waiting upstream when `kind`
    /// is [`MessageKind::Question`], for cross-peer cycle detection.
    pub ask_chain: &'a [String],
}

/// Carries a proxy seat's mail to the dove its agent lives on. Invoked after
/// releasing the hub lock so serialization and transport never block the bus.
pub(crate) type Relay = Arc<dyn Fn(Outgoing<'_>) + Send + Sync>;

/// Deferred relay invocation collected while holding the hub lock and fired
/// immediately after dropping it.
struct PendingRelay {
    relay: Relay,
    id: i64,
    from: Arc<str>,
    kind: MessageKind,
    body: String,
    reply_to: Option<i64>,
    ask_chain: Vec<String>,
}

fn dispatch_relays(relays: Vec<PendingRelay>) {
    for pending in relays {
        (pending.relay)(Outgoing {
            id: pending.id,
            from: &pending.from,
            kind: pending.kind,
            body: &pending.body,
            reply_to: pending.reply_to,
            ask_chain: &pending.ask_chain,
        });
    }
}

/// Why a remote [`MessageKind::Question`] could not be delivered locally.
#[derive(Debug)]
pub(crate) enum RemoteDeliverError {
    /// Delivering this question would form a cross-peer `ask_agent` cycle.
    Cycle(String),
    /// Any other delivery failure (empty body, no agent running in repo, etc.).
    Other(String),
}

/// A question for an agent of the run that already finished: the agent
/// comes back from its own transcript to answer it.
pub(crate) struct Revive {
    /// The finished agent's name and its node (`None`: it finished before
    /// dove restarted; its definition's in the built-in flow).
    pub name: Arc<str>,
    pub node: Option<NodePath>,
    /// Who asks, and the question's id and text.
    pub asker: Arc<str>,
    pub question: i64,
    pub body: String,
}

/// Runs a [`Revive`] to its end (the revived agent answers on the bus, or
/// its result is the answer); nothing after its node runs again. Blocking.
pub(crate) type Reviver = Arc<dyn Fn(Revive) + Send + Sync>;

/// What a proxy seat shows of the teammate's agent it stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Remote {
    /// Immutable teammate identity (`PeerId`).
    pub peer_id: String,
    /// The agent's wire name on its own dove.
    pub agent: String,
    /// The teammate's name.
    pub owner: String,
    pub handle: String,
    pub role: String,
    /// Their lead (`@<handle>` reaches it).
    pub lead: bool,
    pub status: String,
    pub task: Option<String>,
    pub activity: Option<String>,
    pub files: Vec<String>,
}

/// A seat standing for a teammate's agent: what is posted to it goes to
/// `relay` instead of a mailbox.
struct Proxy {
    relay: Relay,
    remote: Remote,
}

/// What an agent is doing, as peers see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presence {
    Starting,
    Working,
    /// Blocked until the user answers its approval request.
    Approval,
    Idle,
    /// Gone: a subagent that yielded.
    Done,
}

/// How a message reached one recipient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Receipt {
    /// A pending `inbox`/`ask_agent` wait took it.
    Waiting,
    /// Busy: it sees it at its next step.
    NextStep,
    /// Idle: woken with a turn.
    Woken,
    /// Idle, not taking wake-ups (or not started yet): it sees it on its next turn.
    Queued,
    /// A teammate's agent: sent to their dove.
    Remote,
}

impl Receipt {
    pub fn describe(self) -> &'static str {
        match self {
            Receipt::Waiting => "received by its wait",
            Receipt::NextStep => "working; sees it at its next step",
            Receipt::Woken => "was idle; woken",
            Receipt::Queued => "queued; sees it on its next turn",
            Receipt::Remote => "sent to their dove",
        }
    }
}

/// A message as stored, with the reading recipient's state when it was
/// fetched for one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stored {
    pub id: i64,
    pub session: String,
    /// `#flock`, `#<team>` or `dm:<names>`.
    pub conversation: String,
    pub from: String,
    /// The channel, or the recipients' names joined by `, `.
    pub to: String,
    pub kind: MessageKind,
    pub body: String,
    pub reply_to: Option<i64>,
    pub requires_ack: bool,
    pub created_at: i64,
    pub delivered_at: Option<i64>,
    pub read_at: Option<i64>,
    pub acked_at: Option<i64>,
}

impl Stored {
    fn is_channel(&self) -> bool {
        self.conversation.starts_with('#')
    }
}

/// What `send` did.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sent {
    pub id: i64,
    /// `#flock`, `#<team>`, or `None` for a direct message.
    pub channel: Option<String>,
    pub receipts: Vec<(Arc<str>, Receipt)>,
}

/// How `ask` ended.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Asked {
    Answered { question: i64, answer: Stored },
    TimedOut { question: i64, to: Arc<str> },
}

/// What `wait_agents` collected.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentsWaited {
    /// Unread results of finished workers, oldest first.
    pub results: Vec<Stored>,
    /// Every other unread message.
    pub mail: Vec<Stored>,
    /// The awaited workers still running.
    pub running: Vec<Arc<str>>,
    pub timed_out: bool,
}

/// An agent of a run as the database remembers it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SavedAgent {
    pub name: String,
    /// Its definition (`worker`, `runner`, ...).
    pub agent: String,
    pub role: Option<String>,
    pub task: String,
    /// `running`, `done`, `failed`, `stopped` (on purpose: the user, its
    /// lead or its parent's end) or `interrupted` (dove closed or crashed
    /// while it ran: what `Command::Resume` brings back).
    pub status: String,
    /// Its last tool call's title.
    pub activity: Option<String>,
    /// Files it changed.
    pub files: Vec<String>,
    /// The preamble it ran with (the spawner's role block), which a revival
    /// runs with again; `None` in a row saved before preambles were kept.
    pub preamble: Option<String>,
    /// The peers its prompt block named when it started, likewise.
    pub peers: Option<String>,
    /// The agent that started it; `None`: the lead (and rows saved before
    /// parents were kept).
    pub parent: Option<String>,
    /// How it was started (its model, effort, output schema, own copy and
    /// merge mode, as JSON), which a revival starts it with again; `None`
    /// in a row saved before that was kept.
    pub spec: Option<String>,
    /// The flow node it was a copy of; `None` in a row saved before nodes
    /// were kept (or outside a flow node).
    pub node: Option<NodePath>,
    /// When its row last changed (ms since the epoch): its start, its last
    /// activity or its end.
    pub updated_at: i64,
}

/// How an agent left the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// It yielded.
    Done,
    Failed,
    /// Stopped before finishing: on purpose (`stopped`) when it was told to
    /// ([`Member::stop_descendants`], [`Member::stopping`]), else cut off
    /// with the session (`interrupted`).
    Stopped,
}

/// Whether a worker's end waits for its `task` call ([`Member::hold`]).
#[derive(Default)]
enum Held {
    /// It doesn't: its result goes out as it finishes.
    #[default]
    No,
    /// Started before its call ran, still at work.
    Working,
    /// Started before its call ran, and finished: its result, whether it
    /// was `quiet`, and how it ended.
    Finished { envelope: String, quiet: bool, end: End },
}

/// `task_claim`'s outcome.
enum Claim {
    Claimed,
    Yours,
    HeldBy(String),
    Closed(TaskState),
    Missing,
}

// ===== the database =====

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS messages (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id   TEXT NOT NULL,
    conversation TEXT NOT NULL,
    from_agent   TEXT NOT NULL,
    to_agent     TEXT NOT NULL,
    kind         TEXT NOT NULL,
    body         TEXT NOT NULL,
    reply_to     INTEGER,
    thread_id    INTEGER,
    requires_ack INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_session ON messages(session_id, id);
CREATE INDEX IF NOT EXISTS messages_reply ON messages(reply_to);

CREATE TABLE IF NOT EXISTS message_recipients (
    message_id   INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    session_id   TEXT NOT NULL,
    agent        TEXT NOT NULL,
    delivered_at INTEGER,
    read_at      INTEGER,
    acked_at     INTEGER,
    PRIMARY KEY (message_id, session_id, agent)
);
CREATE INDEX IF NOT EXISTS message_recipients_agent ON message_recipients(session_id, agent, read_at);

CREATE TABLE IF NOT EXISTS flock_tasks (
    session_id TEXT NOT NULL,
    number     INTEGER NOT NULL,
    title      TEXT NOT NULL,
    detail     TEXT,
    status     TEXT NOT NULL,
    claimed_by TEXT,
    note       TEXT,
    cut_from   TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (session_id, number)
);

CREATE TABLE IF NOT EXISTS flock_agents (
    session_id TEXT NOT NULL,
    name       TEXT NOT NULL,
    agent      TEXT NOT NULL,
    role       TEXT,
    task       TEXT NOT NULL,
    status     TEXT NOT NULL,
    activity   TEXT,
    files      TEXT NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL,
    preamble   TEXT,
    peers      TEXT,
    parent     TEXT,
    spec       TEXT,
    findings   TEXT,
    node       TEXT,
    PRIMARY KEY (session_id, name)
);

CREATE TABLE IF NOT EXISTS flock_presence (
    session_id TEXT PRIMARY KEY,
    project    TEXT NOT NULL,
    folder     TEXT NOT NULL,
    ask        TEXT NOT NULL,
    files      TEXT NOT NULL,
    agents     INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS flock_entries (
    session_id TEXT NOT NULL,
    agent      TEXT NOT NULL,
    seq        INTEGER NOT NULL,
    entry      TEXT NOT NULL,
    PRIMARY KEY (session_id, agent, seq)
);
";

const COLUMNS: &str =
    "m.id, m.session_id, m.conversation, m.from_agent, m.to_agent, m.kind, m.body, m.reply_to, m.requires_ack, m.created_at";
const RECIPIENT_COLUMNS: &str = "r.delivered_at, r.read_at, r.acked_at";

/// A message to store.
struct NewMessage<'a> {
    session: &'a str,
    conversation: &'a str,
    from: &'a str,
    to: &'a str,
    kind: MessageKind,
    body: &'a str,
    reply_to: Option<i64>,
    requires_ack: bool,
    at: i64,
}

#[derive(Clone, Copy)]
enum Mark {
    Delivered,
    Read,
    Acked,
}

/// Create the bus tables in `db`; tables of a database created before
/// their newer columns get them in place.
///
/// A dove from before `flock_agents.parent` saved every agent that ended
/// unfinished as `interrupted`, the ones the user stopped too, and left the
/// ones it was running (or crashed on) `running`: none of that says dove's
/// closing cut them off, so the upgrade settles them as `stopped` and
/// nothing of theirs is offered to resume.
fn create_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(SCHEMA)?;
    let newer = [
        ("flock_agents", "preamble"),
        ("flock_agents", "peers"),
        ("flock_agents", "parent"),
        ("flock_agents", "spec"),
        ("flock_agents", "findings"),
        ("flock_agents", "node"),
        ("flock_tasks", "cut_from"),
    ];
    for (table, column) in newer {
        let present = db.prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"))?.exists([column])?;
        if !present {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
            if (table, column) == ("flock_agents", "parent") {
                db.execute_batch("UPDATE flock_agents SET status = 'stopped' WHERE status IN ('interrupted', 'running')")?;
            }
        }
    }
    Ok(())
}

/// The bus tables: in `dove.db` on the [`SessionStore`]'s own connection
/// (so the two never race each other's transactions), or in memory.
pub(crate) enum Store {
    Sessions(Arc<SessionStore>),
    Memory(Mutex<Connection>),
}

impl Store {
    pub fn sessions(sessions: Arc<SessionStore>) -> anyhow::Result<Self> {
        create_schema(&sessions.connection())?;
        Ok(Self::Sessions(sessions))
    }

    pub fn memory() -> Self {
        let db = Connection::open_in_memory().expect("SQLite opens in memory");
        db.pragma_update(None, "foreign_keys", true).expect("foreign keys switch on");
        create_schema(&db).expect("the bus schema applies");
        Self::Memory(Mutex::new(db))
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        match self {
            Store::Sessions(sessions) => sessions.connection(),
            Store::Memory(db) => db.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    /// Store `message` for `recipients` (session, name); its id.
    fn insert(&self, message: &NewMessage<'_>, recipients: &[(String, Arc<str>)]) -> anyhow::Result<i64> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let thread: Option<i64> = match message.reply_to {
            Some(parent) => {
                tx.query_row("SELECT COALESCE(thread_id, id) FROM messages WHERE id = ?1", [parent], |row| row.get(0)).optional()?
            }
            None => None,
        };
        tx.execute(
            "INSERT INTO messages (session_id, conversation, from_agent, to_agent, kind, body, reply_to, thread_id, \
             requires_ack, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                message.session,
                message.conversation,
                message.from,
                message.to,
                kind_name(message.kind),
                message.body,
                message.reply_to,
                thread,
                message.requires_ack,
                message.at,
            ],
        )?;
        let id = tx.last_insert_rowid();
        for (session, agent) in recipients {
            tx.execute(
                "INSERT OR IGNORE INTO message_recipients (message_id, session_id, agent) VALUES (?1, ?2, ?3)",
                params![id, session, &**agent],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn message(&self, id: i64) -> anyhow::Result<Option<Stored>> {
        let query = format!("SELECT {COLUMNS}, NULL, NULL, NULL FROM messages m WHERE m.id = ?1");
        Ok(self.db().query_row(&query, [id], stored_row).optional()?)
    }

    /// Messages `ids` as received by `agent`, in id order (unknown ones left out).
    fn received(&self, session: &str, agent: &str, ids: &[i64]) -> anyhow::Result<Vec<Stored>> {
        let db = self.db();
        let query = format!(
            "SELECT {COLUMNS}, {RECIPIENT_COLUMNS} FROM messages m JOIN message_recipients r ON r.message_id = m.id \
             WHERE m.id = ?1 AND r.session_id = ?2 AND r.agent = ?3"
        );
        let mut statement = db.prepare_cached(&query)?;
        let mut out = Vec::new();
        for id in ids {
            if let Some(row) = statement.query_row(params![id, session, agent], stored_row).optional()? {
                out.push(row);
            }
        }
        out.sort_by_key(|message| message.id);
        Ok(out)
    }

    fn mark(&self, session: &str, agent: &str, ids: &[i64], mark: Mark, at: i64) -> anyhow::Result<()> {
        let sql = match mark {
            Mark::Delivered => "UPDATE message_recipients SET delivered_at = COALESCE(delivered_at, ?4)",
            Mark::Read => "UPDATE message_recipients SET delivered_at = COALESCE(delivered_at, ?4), read_at = COALESCE(read_at, ?4)",
            Mark::Acked => {
                "UPDATE message_recipients SET delivered_at = COALESCE(delivered_at, ?4), read_at = COALESCE(read_at, ?4), \
                 acked_at = COALESCE(acked_at, ?4)"
            }
        };
        let sql = format!("{sql} WHERE message_id = ?1 AND session_id = ?2 AND agent = ?3");
        let db = self.db();
        let mut statement = db.prepare_cached(&sql)?;
        for id in ids {
            statement.execute(params![id, session, agent, at])?;
        }
        Ok(())
    }

    /// `agent`'s messages, oldest first: the newest `limit` (unread only, or all).
    #[cfg(test)]
    pub fn inbox(&self, session: &str, agent: &str, unread_only: bool, limit: usize) -> anyhow::Result<Vec<Stored>> {
        self.inbox_after(session, agent, unread_only, 0, limit)
    }

    /// `agent`'s messages, oldest first: the newest `limit` (unread only, or
    /// all), hiding intra-session messages with `id <= after_id` while keeping
    /// cross-session messages (from other runs or Live Share).
    fn inbox_after(&self, session: &str, agent: &str, unread_only: bool, after_id: i64, limit: usize) -> anyhow::Result<Vec<Stored>> {
        let query = format!(
            "SELECT {COLUMNS}, {RECIPIENT_COLUMNS} FROM messages m JOIN message_recipients r ON r.message_id = m.id \
             WHERE r.session_id = ?1 AND r.agent = ?2 AND (?3 = 0 OR r.read_at IS NULL) \
             AND (m.session_id != ?1 OR m.id > ?4) ORDER BY m.id DESC LIMIT ?5"
        );
        let db = self.db();
        let mut statement = db.prepare_cached(&query)?;
        let rows = statement.query_map(params![session, agent, unread_only, after_id, limit as i64], stored_row)?;
        let mut out = rows.collect::<Result<Vec<_>, _>>()?;
        out.reverse();
        Ok(out)
    }

    /// Messages whose text, sender or recipients contain `query`, newest
    /// first; within `session` when given.
    #[cfg(test)]
    pub fn search(&self, session: Option<&str>, query: &str, limit: usize) -> anyhow::Result<Vec<Stored>> {
        self.search_after(session, query, 0, limit)
    }

    /// Like [`Self::search`], excluding messages with `id <= after_id`.
    fn search_after(&self, session: Option<&str>, query: &str, after_id: i64, limit: usize) -> anyhow::Result<Vec<Stored>> {
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let sql = format!(
            "SELECT {COLUMNS}, NULL, NULL, NULL FROM messages m WHERE (?1 IS NULL OR m.session_id = ?1) AND m.id > ?4 AND \
             (m.body LIKE ?2 ESCAPE '\\' OR m.from_agent LIKE ?2 ESCAPE '\\' OR m.to_agent LIKE ?2 ESCAPE '\\') \
             ORDER BY m.id DESC LIMIT ?3"
        );
        let db = self.db();
        let mut statement = db.prepare_cached(&sql)?;
        let rows = statement.query_map(params![session, pattern, limit as i64, after_id], stored_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Highest message id sent within `session` (0 when none).
    fn max_message_id(&self, session: &str) -> anyhow::Result<i64> {
        Ok(self.db().query_row("SELECT COALESCE(MAX(id), 0) FROM messages WHERE session_id = ?1", [session], |row| row.get(0))?)
    }

    /// Whether message `id` was sent inside `session` at or before `floor`.
    fn is_session_message_at_or_before(&self, session: &str, id: i64, floor: i64) -> bool {
        if id > floor {
            return false;
        }
        self.db()
            .query_row("SELECT 1 FROM messages WHERE id = ?1 AND session_id = ?2", params![id, session], |_| Ok(()))
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// What was recorded in the brief of `session`'s team, oldest first.
    fn brief(&self, session: &str) -> anyhow::Result<Vec<Stored>> {
        let sql =
            format!("SELECT {COLUMNS}, NULL, NULL, NULL FROM messages m WHERE m.session_id = ?1 AND m.conversation = ?2 ORDER BY m.id");
        let db = self.db();
        let mut statement = db.prepare_cached(&sql)?;
        let rows = statement.query_map(params![session, BRIEF], stored_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Whether `agent` received message `id`.
    fn is_recipient(&self, session: &str, agent: &str, id: i64) -> anyhow::Result<bool> {
        Ok(self
            .db()
            .query_row(
                "SELECT 1 FROM message_recipients WHERE message_id = ?1 AND session_id = ?2 AND agent = ?3",
                params![id, session, agent],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Whether any seat in `session` received message `id`.
    fn has_recipient_in_session(&self, session: &str, id: i64) -> anyhow::Result<bool> {
        Ok(self
            .db()
            .query_row("SELECT 1 FROM message_recipients WHERE message_id = ?1 AND session_id = ?2 LIMIT 1", params![id, session], |_| {
                Ok(())
            })
            .optional()?
            .is_some())
    }

    /// The answer to question `id`, if any.
    fn answer_of(&self, id: i64) -> anyhow::Result<Option<i64>> {
        Ok(self
            .db()
            .query_row("SELECT id FROM messages WHERE kind = 'answer' AND reply_to = ?1 LIMIT 1", [id], |row| row.get(0))
            .optional()?)
    }

    /// A provisional session id became the real one.
    fn rename_session(&self, old: &str, new: &str) -> anyhow::Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        for table in ["messages", "message_recipients", "flock_tasks", "flock_agents", "flock_entries"] {
            tx.execute(&format!("UPDATE {table} SET session_id = ?2 WHERE session_id = ?1"), params![old, new])?;
        }
        tx.commit()?;
        Ok(())
    }

    // ----- agents and their transcripts -----

    /// An agent of the run started (or was revived) under `parent` (`None`:
    /// the lead): `running`.
    #[allow(clippy::too_many_arguments)] // Persists every column of one `flock_agents` start row directly.
    fn agent_started(
        &self,
        session: &str,
        name: &str,
        agent: &str,
        role: Option<&str>,
        task: &str,
        parent: Option<&str>,
        node: Option<&str>,
        at: i64,
    ) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT INTO flock_agents (session_id, name, agent, role, task, status, updated_at, parent, node) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6, ?7, ?8) \
             ON CONFLICT (session_id, name) DO UPDATE SET agent = ?3, role = ?4, task = ?5, status = 'running', updated_at = ?6, \
             parent = ?7, node = COALESCE(?8, flock_agents.node)",
            params![session, name, agent, role, task, at, parent, node],
        )?;
        Ok(())
    }

    fn agent_ended(&self, session: &str, name: &str, status: &str, at: i64) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE flock_agents SET status = ?3, updated_at = ?4 WHERE session_id = ?1 AND name = ?2",
            params![session, name, status, at],
        )?;
        Ok(())
    }

    /// Keep `text` in `column` (`preamble` or `peers`) of `name`'s row: what
    /// a revival needs to run with the system prompt it had.
    fn agent_prompt_part(&self, session: &str, name: &str, column: &str, text: &str) -> anyhow::Result<()> {
        self.db()
            .execute(&format!("UPDATE flock_agents SET {column} = ?3 WHERE session_id = ?1 AND name = ?2"), params![session, name, text])?;
        Ok(())
    }

    /// Add `findings`, a review's of what the finished agent `name` changed:
    /// it starts with them when it comes back.
    fn keep_findings(&self, session: &str, name: &str, findings: &str) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE flock_agents SET findings = COALESCE(findings || char(10), '') || ?3 WHERE session_id = ?1 AND name = ?2",
            params![session, name, findings],
        )?;
        Ok(())
    }

    /// What [`Self::keep_findings`] kept for `name`, once.
    fn take_findings(&self, session: &str, name: &str) -> anyhow::Result<Option<String>> {
        let db = self.db();
        let row = params![session, name];
        let found = db
            .query_row("SELECT findings FROM flock_agents WHERE session_id = ?1 AND name = ?2", row, |row| row.get(0))
            .optional()?
            .flatten();
        if found.is_some() {
            db.execute("UPDATE flock_agents SET findings = NULL WHERE session_id = ?1 AND name = ?2", row)?;
        }
        Ok(found)
    }

    /// What it did last, and the files it changed (added to the ones
    /// before).
    fn agent_activity(&self, session: &str, name: &str, activity: &str, files: &[String], at: i64) -> anyhow::Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let known: Option<String> = tx
            .query_row("SELECT files FROM flock_agents WHERE session_id = ?1 AND name = ?2", params![session, name], |row| row.get(0))
            .optional()?;
        let mut all: Vec<String> = known.unwrap_or_default().lines().map(str::to_owned).collect();
        for file in files {
            if !all.contains(file) {
                all.push(file.clone());
            }
        }
        tx.execute(
            "UPDATE flock_agents SET activity = ?3, files = ?4, updated_at = ?5 WHERE session_id = ?1 AND name = ?2",
            params![session, name, activity, all.join("\n"), at],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn saved_agents(&self, session: &str) -> anyhow::Result<Vec<SavedAgent>> {
        let db = self.db();
        let mut statement = db.prepare_cached(
            "SELECT name, agent, role, task, status, activity, files, preamble, peers, parent, spec, node, updated_at FROM flock_agents \
             WHERE session_id = ?1 ORDER BY updated_at",
        )?;
        let rows = statement.query_map([session], |row| {
            Ok(SavedAgent {
                name: row.get(0)?,
                agent: row.get(1)?,
                role: row.get(2)?,
                task: row.get(3)?,
                status: row.get(4)?,
                activity: row.get(5)?,
                files: row.get::<_, String>(6)?.lines().map(str::to_owned).collect(),
                preamble: row.get(7)?,
                peers: row.get(8)?,
                parent: row.get(9)?,
                spec: row.get(10)?,
                node: row.get::<_, Option<String>>(11)?.map(NodePath::from),
                updated_at: row.get(12)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Every `running` agent of `session` (none is, after a restart) is
    /// `interrupted`.
    fn interrupt_running(&self, session: &str, at: i64) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE flock_agents SET status = 'interrupted', updated_at = ?2 WHERE session_id = ?1 AND status = 'running'",
            params![session, at],
        )?;
        Ok(())
    }

    /// Every `interrupted` agent of `session` is `stopped`: they went on
    /// (each is `running` again once it starts), or the user went on
    /// without them.
    fn settle_interrupted(&self, session: &str, at: i64) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE flock_agents SET status = 'stopped', updated_at = ?2 WHERE session_id = ?1 AND status = 'interrupted'",
            params![session, at],
        )?;
        Ok(())
    }

    fn save_entry(&self, session: &str, agent: &str, seq: i64, entry: &str) -> anyhow::Result<()> {
        self.db().execute(
            "INSERT OR REPLACE INTO flock_entries (session_id, agent, seq, entry) VALUES (?1, ?2, ?3, ?4)",
            params![session, agent, seq, entry],
        )?;
        Ok(())
    }

    fn entries(&self, session: &str, agent: &str) -> anyhow::Result<Vec<String>> {
        let db = self.db();
        let mut statement = db.prepare_cached("SELECT entry FROM flock_entries WHERE session_id = ?1 AND agent = ?2 ORDER BY seq")?;
        let rows = statement.query_map(params![session, agent], |row| row.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Remove every trace of `agent` in `session`: its row, its transcript,
    /// what it sent (whose ids it returns) and was sent; its claims open
    /// again (true when it held one).
    fn forget_agent(&self, session: &str, agent: &str, at: i64) -> anyhow::Result<(Vec<i64>, bool)> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let sent = {
            let mut statement = tx.prepare("SELECT id FROM messages WHERE session_id = ?1 AND from_agent = ?2")?;
            let rows = statement.query_map(params![session, agent], |row| row.get(0))?;
            rows.collect::<Result<Vec<i64>, _>>()?
        };
        tx.execute(
            "DELETE FROM message_recipients WHERE message_id IN \
             (SELECT id FROM messages WHERE session_id = ?1 AND from_agent = ?2) OR (session_id = ?1 AND agent = ?2)",
            params![session, agent],
        )?;
        tx.execute("DELETE FROM messages WHERE session_id = ?1 AND from_agent = ?2", params![session, agent])?;
        tx.execute("DELETE FROM flock_agents WHERE session_id = ?1 AND name = ?2", params![session, agent])?;
        tx.execute("DELETE FROM flock_entries WHERE session_id = ?1 AND agent = ?2", params![session, agent])?;
        let released = tx.execute(
            "UPDATE flock_tasks SET status = 'open', claimed_by = NULL, updated_at = ?3 \
             WHERE session_id = ?1 AND claimed_by = ?2 AND status = 'claimed'",
            params![session, agent, at],
        )?;
        tx.commit()?;
        Ok((sent, released > 0))
    }

    // ----- the board -----

    fn task_add(&self, session: &str, title: &str, detail: Option<&str>, by: &str, at: i64) -> anyhow::Result<BoardTask> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let number: i64 =
            tx.query_row("SELECT COALESCE(MAX(number), 0) + 1 FROM flock_tasks WHERE session_id = ?1", [session], |row| row.get(0))?;
        tx.execute(
            "INSERT INTO flock_tasks (session_id, number, title, detail, status, created_by, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?6)",
            params![session, number, title, detail, by, at],
        )?;
        tx.commit()?;
        Ok(BoardTask {
            id: task_ref(number).into(),
            title: title.to_owned(),
            detail: detail.map(str::to_owned),
            status: TaskState::Open,
            claimed_by: None,
            note: None,
        })
    }

    pub fn tasks(&self, session: &str) -> anyhow::Result<Vec<BoardTask>> {
        self.tasks_after(session, 0)
    }

    fn tasks_after(&self, session: &str, after_number: i64) -> anyhow::Result<Vec<BoardTask>> {
        let db = self.db();
        let mut statement = db.prepare_cached(
            "SELECT number, title, detail, status, claimed_by, note FROM flock_tasks \
             WHERE session_id = ?1 AND number > ?2 ORDER BY number",
        )?;
        let rows = statement.query_map(params![session, after_number], task_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Highest board task number in `session` (0 when none).
    fn max_task_number(&self, session: &str) -> anyhow::Result<i64> {
        Ok(self.db().query_row("SELECT COALESCE(MAX(number), 0) FROM flock_tasks WHERE session_id = ?1", [session], |row| row.get(0))?)
    }

    /// What `session` says of itself to other dove processes; `None`: it
    /// isn't at work.
    fn publish(&self, session: &str, posting: Option<&Posting>) -> anyhow::Result<()> {
        let db = self.db();
        match posting {
            Some(it) => db.execute(
                "INSERT OR REPLACE INTO flock_presence (session_id, project, folder, ask, files, agents, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![session, it.project, it.folder, it.ask, it.files, it.agents as i64, now_ms()],
            )?,
            None => db.execute("DELETE FROM flock_presence WHERE session_id = ?1", [session])?,
        };
        Ok(())
    }

    /// The tasks at work on `project` in other dove processes. What a
    /// process that is gone left goes.
    fn distant(&self, project: &Path) -> anyhow::Result<Vec<Distant>> {
        let Store::Sessions(sessions) = self else { return Ok(Vec::new()) };
        let Some(agent_dir) = sessions.agent_dir() else { return Ok(Vec::new()) };
        let db = self.db();
        let mut statement = db.prepare_cached(
            "SELECT session_id, project, folder, ask, files, agents, updated_at FROM flock_presence WHERE project = ?1 \
             ORDER BY session_id",
        )?;
        let rows = statement.query_map([project.to_string_lossy()], |row| {
            let posting = Posting {
                project: row.get(1)?,
                folder: row.get(2)?,
                ask: row.get(3)?,
                files: row.get(4)?,
                agents: row.get::<_, i64>(5)?.try_into().unwrap_or(0),
            };
            Ok((Distant::new(row.get(0)?, posting), row.get::<_, i64>(6)?))
        })?;
        let mut distant = Vec::new();
        for (task, at) in rows.collect::<Result<Vec<_>, _>>()? {
            match owner::holder(agent_dir, &task.session) {
                Holder::AnotherProcess => distant.push(task),
                Holder::ThisProcess => {}
                Holder::Nobody => {
                    db.execute("DELETE FROM flock_presence WHERE session_id = ?1 AND updated_at = ?2", params![task.session, at])?;
                }
            }
        }
        Ok(distant)
    }

    /// All tasks in `session` after `after_number` with who created each.
    fn tasks_with_creator_after(&self, session: &str, after_number: i64) -> anyhow::Result<Vec<(BoardTask, String)>> {
        let db = self.db();
        let mut statement = db.prepare_cached(
            "SELECT number, title, detail, status, claimed_by, note, created_by FROM flock_tasks \
             WHERE session_id = ?1 AND number > ?2 ORDER BY number",
        )?;
        let rows = statement.query_map(params![session, after_number], |row| Ok((task_row(row)?, row.get(6)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// The open ones after `after_number`, and who put each on the board.
    fn open_tasks_after(&self, session: &str, after_number: i64) -> anyhow::Result<Vec<(BoardTask, String)>> {
        let db = self.db();
        let mut statement = db.prepare_cached(
            "SELECT number, title, detail, status, claimed_by, note, created_by FROM flock_tasks \
             WHERE session_id = ?1 AND status = 'open' AND number > ?2 ORDER BY number",
        )?;
        let rows = statement.query_map(params![session, after_number], |row| Ok((task_row(row)?, row.get(6)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn task(&self, session: &str, number: i64) -> anyhow::Result<Option<BoardTask>> {
        Ok(self
            .db()
            .query_row(
                "SELECT number, title, detail, status, claimed_by, note FROM flock_tasks WHERE session_id = ?1 AND number = ?2",
                params![session, number],
                task_row,
            )
            .optional()?)
    }

    fn task_with_creator(&self, session: &str, number: i64) -> anyhow::Result<Option<(BoardTask, String)>> {
        Ok(self
            .db()
            .query_row(
                "SELECT number, title, detail, status, claimed_by, note, created_by FROM flock_tasks \
                 WHERE session_id = ?1 AND number = ?2",
                params![session, number],
                |row| Ok((task_row(row)?, row.get(6)?)),
            )
            .optional()?)
    }

    /// The task `agent` holds.
    fn claimed_by(&self, session: &str, agent: &str) -> anyhow::Result<Option<BoardTask>> {
        self.claimed_by_after(session, agent, 0)
    }

    /// The task `agent` holds with `number > after_number`.
    fn claimed_by_after(&self, session: &str, agent: &str, after_number: i64) -> anyhow::Result<Option<BoardTask>> {
        Ok(self
            .db()
            .query_row(
                "SELECT number, title, detail, status, claimed_by, note FROM flock_tasks \
                 WHERE session_id = ?1 AND claimed_by = ?2 AND status = 'claimed' AND number > ?3 ORDER BY number LIMIT 1",
                params![session, agent, after_number],
                task_row,
            )
            .optional()?)
    }

    /// Claim `number` for `agent` when it is open (one conditional update,
    /// so two claimers can't both win).
    fn claim(&self, session: &str, number: i64, agent: &str, at: i64) -> anyhow::Result<Claim> {
        let changed = self.db().execute(
            "UPDATE flock_tasks SET status = 'claimed', claimed_by = ?3, cut_from = NULL, updated_at = ?4 \
             WHERE session_id = ?1 AND number = ?2 AND status = 'open'",
            params![session, number, agent, at],
        )?;
        if changed == 1 {
            return Ok(Claim::Claimed);
        }
        Ok(match self.task(session, number)? {
            None => Claim::Missing,
            Some(task) if task.status == TaskState::Claimed => match task.claimed_by {
                Some(holder) if *holder == *agent => Claim::Yours,
                holder => Claim::HeldBy(holder.map(|h| h.to_string()).unwrap_or_default()),
            },
            Some(task) => Claim::Closed(task.status),
        })
    }

    /// `number` is `status` (whoever held it when dove's closing cut them
    /// off is forgotten: see [`Self::task_cut`]).
    fn set_task(
        &self,
        session: &str,
        number: i64,
        status: TaskState,
        claimed_by: Option<&str>,
        note: Option<&str>,
        at: i64,
    ) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE flock_tasks SET status = ?3, claimed_by = ?4, note = COALESCE(?5, note), cut_from = NULL, updated_at = ?6 \
             WHERE session_id = ?1 AND number = ?2",
            params![session, number, state_name(status), claimed_by, note, at],
        )?;
        Ok(())
    }

    /// `number` is open again because dove's closing cut `holder` off: it
    /// is `holder`'s again when `Command::Resume` brings `holder` back.
    fn task_cut(&self, session: &str, number: i64, holder: &str) -> anyhow::Result<()> {
        self.db().execute(
            "UPDATE flock_tasks SET cut_from = ?3 WHERE session_id = ?1 AND number = ?2 AND status = 'open'",
            params![session, number, holder],
        )?;
        Ok(())
    }

    /// The open tasks dove's closing took from `holder`.
    fn tasks_cut_from(&self, session: &str, holder: &str) -> anyhow::Result<Vec<i64>> {
        let db = self.db();
        let mut statement = db
            .prepare_cached("SELECT number FROM flock_tasks WHERE session_id = ?1 AND status = 'open' AND cut_from = ?2 ORDER BY number")?;
        let rows = statement.query_map(params![session, holder], |row| row.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Nobody takes back what dove's closing cut off in `session`.
    fn forget_cuts(&self, session: &str) -> anyhow::Result<()> {
        self.db().execute("UPDATE flock_tasks SET cut_from = NULL WHERE session_id = ?1", params![session])?;
        Ok(())
    }
}

fn stored_row(row: &Row<'_>) -> rusqlite::Result<Stored> {
    Ok(Stored {
        id: row.get(0)?,
        session: row.get(1)?,
        conversation: row.get(2)?,
        from: row.get(3)?,
        to: row.get(4)?,
        kind: parse_kind(&row.get::<_, String>(5)?),
        body: row.get(6)?,
        reply_to: row.get(7)?,
        requires_ack: row.get(8)?,
        created_at: row.get(9)?,
        delivered_at: row.get(10)?,
        read_at: row.get(11)?,
        acked_at: row.get(12)?,
    })
}

fn task_row(row: &Row<'_>) -> rusqlite::Result<BoardTask> {
    Ok(BoardTask {
        id: task_ref(row.get(0)?).into(),
        title: row.get(1)?,
        detail: row.get(2)?,
        status: parse_state(&row.get::<_, String>(3)?),
        claimed_by: row.get::<_, Option<String>>(4)?.map(Into::into),
        note: row.get(5)?,
    })
}

fn kind_name(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Message => "message",
        MessageKind::Question => "question",
        MessageKind::Answer => "answer",
        MessageKind::Handoff => "handoff",
        MessageKind::Result => "result",
    }
}

fn parse_kind(name: &str) -> MessageKind {
    match name {
        "question" => MessageKind::Question,
        "answer" => MessageKind::Answer,
        "handoff" => MessageKind::Handoff,
        "result" => MessageKind::Result,
        _ => MessageKind::Message,
    }
}

/// A question, a handoff or a `[BLOCKER:topic]`: someone is held up until
/// it is read.
fn is_urgent(kind: MessageKind, body: &str) -> bool {
    use super::mailbox_policy::{MailIntent, parse_structured_intent};
    match kind {
        MessageKind::Question | MessageKind::Handoff => true,
        MessageKind::Message => parse_structured_intent(body).is_some_and(|(intent, _)| intent == MailIntent::Blocker),
        _ => false,
    }
}

fn state_name(state: TaskState) -> &'static str {
    match state {
        TaskState::Open => "open",
        TaskState::Claimed => "claimed",
        TaskState::Done => "done",
        TaskState::Dropped => "dropped",
    }
}

fn parse_state(name: &str) -> TaskState {
    match name {
        "claimed" => TaskState::Claimed,
        "done" => TaskState::Done,
        "dropped" => TaskState::Dropped,
        _ => TaskState::Open,
    }
}

pub(crate) fn task_ref(number: i64) -> String {
    format!("T-{number}")
}

/// `T-3`, `t-3`, `3` → 3.
pub(crate) fn parse_task_ref(text: &str) -> Option<i64> {
    let text = text.trim();
    let digits = text.strip_prefix("T-").or_else(|| text.strip_prefix("t-")).unwrap_or(text);
    digits.parse().ok().filter(|n| *n > 0)
}

/// `12`, `#12` → 12.
pub(crate) fn parse_message_ref(text: &str) -> Option<i64> {
    text.trim().trim_start_matches('#').parse().ok().filter(|n| *n > 0)
}

// ===== the hub =====

struct Seat {
    run: u64,
    name: Arc<str>,
    role: Arc<str>,
    parent: Option<u64>,
    model: Arc<str>,
    presence: Presence,
    wake: bool,
    notify: Option<Notify>,
    /// Message ids not yet in its context, oldest first.
    pending: VecDeque<i64>,
    /// Running `inbox`/`ask_agent`/`wait_agents` waits.
    waiting: usize,
    /// Messages other than results it has received: `wait_agents` returns
    /// early when this moves.
    mail: u64,
    /// The urgent ones among them ([`is_urgent`]): those end it at once.
    urgent: u64,
    /// The Flock flow node it is a copy of (`None`: the conductor, or a
    /// session outside flows).
    node: Option<NodePath>,
    /// The name a user's flow gives its entry agent (`Analyst1`, as its
    /// node's copies are named): the session's own agent answers to it too.
    alias: Option<Arc<str>>,
    /// Previous names of a Live Share proxy seat after mid-session handle
    /// renames, so in-flight answers still find the renamed seat.
    prior_names: Vec<Arc<str>>,
    /// Told to stop on purpose (the user's Stop, its lead's, its parent's
    /// end): it ends `stopped`. Else an end before it finished is the
    /// session's (dove closing): `interrupted`. Shared with its
    /// [`Member`], which may outlive the seat.
    told_to_stop: Arc<AtomicBool>,
    /// A teammate's agent (Live Share): mail goes to its relay.
    proxy: Option<Proxy>,
    /// Highest `ContractLedger` sequence already shown to this seat.
    last_contract_seq: u64,
    /// Others' changes to files it works on too, for its next step.
    overlaps: Vec<String>,
    /// The peers it knows are live (by name), from its prompt on; `None`:
    /// the lead, which hears of the agents it starts from `task`.
    peers: Option<BTreeSet<Arc<str>>>,
    /// It has the team's brief: from now on it is told what is new in it.
    briefed: bool,
    /// It finished before dove restarted: the seat keeps its name, so it can
    /// be asked.
    earlier: bool,
}

struct Run {
    /// The root's session id (provisional until the session is created).
    session: String,
    store: Arc<Store>,
    /// The root session's UI.
    emit: Emit,
    /// Team channels (`#ui`) and their members.
    channels: BTreeMap<String, BTreeSet<u64>>,
    /// What a resumed run found interrupted, for the lead's next briefing
    /// (dropped when `Command::Resume` takes those agents up instead).
    recovered: Option<String>,
    /// Live Share notices, for the lead's next briefing.
    notice: Option<String>,
    /// Who may message whom (a user's Flock flow); `None`: anyone.
    talk: Option<Arc<TalkPolicy>>,
    /// The flow run its agents work in now, for the live view's message
    /// pulses.
    flow_run: Option<RunId>,
    /// Whether this run opened an existing session id (resume: initial
    /// `set_flow` keeps saved brief, board tasks, and prior finished seats).
    resumed: bool,
    /// Whether [`Member::set_flow`] has already installed a flow on this run;
    /// subsequent calls switch flows and isolate prior-flow state.
    flow_installed: bool,
    /// Whether each new flow run isolates bus state from previous runs
    /// (`true` for custom flows, `false` for the built-in Default team).
    isolate_runs: bool,
    /// Highest `flock_tasks.number` from isolated prior runs/flows; only tasks
    /// with `number > task_floor` are visible in the current run.
    task_floor: i64,
    /// Highest intra-session `messages.id` from isolated prior runs/flows;
    /// intra-session messages with `id <= message_floor` are hidden in the
    /// current run while cross-session messages remain visible.
    message_floor: i64,
    /// Brings a finished agent back to answer a question asked of it (in a
    /// user's flow, over a can-talk wire); `None`: a finished agent can't be
    /// asked.
    reviver: Option<Reviver>,
    /// Board items its agents left open that its lead hasn't been reminded
    /// of ([`Member::unsaid_items`]).
    left_open: BTreeSet<i64>,
    /// Questions asked this flow run over each can-talk wire, by the
    /// asker's node and the asked one's (their limit is the wire's).
    asked: HashMap<(NodePath, NodePath), u32>,
    /// A bridge's run of teammates' agents (Live Share proxies), with no
    /// root of its own.
    team: bool,
    /// Canonical repository root this team run belongs to (only set when
    /// `team == true`): isolates Live Share visibility and delivery per repo.
    team_root: Option<PathBuf>,
    /// A team run whose store is a stand-in until the first local run's
    /// comes.
    adopt: bool,
    /// Conductor-mode flow run: its root runs no entry model and drops
    /// `Inbox::Flock`, so its root seat is hidden from Live Share and
    /// cross-run lead resolution while its spawned workers stay visible.
    conductor: bool,
    /// Monotone contract-superseding ledger for bounded A2A contract digests.
    contracts: super::mailbox_policy::ContractLedger,
    /// What it is working on, for the other tasks of its project.
    work: Work,
    /// Its session is saved, and this process's: other dove processes read
    /// of it.
    posts: bool,
    /// What they read now.
    posted: Option<Posting>,
    /// True while this run is an unpromoted `/btw` side thread: hidden from
    /// Live Share teammate rosters/routing, neighbor briefings, and unsolicited
    /// wakeups until promoted.
    side_thread: bool,
}

/// Longest title of a loose end on the board, in characters; the item's
/// detail has the rest.
const LOOSE_END_CHARS: usize = 160;

/// How many open board items a starting agent is told of.
const BRIEF_ITEMS: usize = 8;

/// Outcome of an active `ask_agent` wait.
enum AskOutcome {
    Pending,
    Answered(i64),
    Failed(String),
}

/// An unanswered remote question received by a local seat, carrying its
/// upstream `ask_chain` for transitive cross-peer cycle detection.
struct IncomingAsk {
    question_id: i64,
    from_seat: u64,
    chain: Vec<String>,
    received_at: Instant,
}

#[derive(Default)]
struct State {
    next: u64,
    seats: HashMap<u64, Seat>,
    runs: HashMap<u64, Run>,
    /// Bus stores by the session store they live in (0: in memory).
    stores: HashMap<usize, Weak<Store>>,
    /// Questions an `ask_agent` is waiting on (by store and message id, as
    /// ids are per database) → pending, answer id, or cycle/failure reason.
    asks: HashMap<(usize, i64), AskOutcome>,
    /// Active `ask_agent` wait edges keyed by `(asker_run, asker_lower_name)`
    /// to `(ask_slot, (target_run, target_lower_name))`. Checked before
    /// blocking so cyclic asks (`A ↔ B`, `A → B → C → A`) fail immediately.
    waiting_on: HashMap<(u64, String), Vec<((usize, i64), (u64, String))>>,
    /// Unanswered remote questions held by each local seat, for transitive
    /// cross-peer `ask_chain` propagation.
    incoming_ask_chains: HashMap<u64, Vec<IncomingAsk>>,
    /// Finished agents currently being revived by `ask_agent`, keyed by
    /// `(run, lower_name)`. Prevents concurrent callers from spawning duplicate
    /// revivals of the same peer while waiting for its new live seat to join.
    reviving: HashSet<(u64, String)>,
    /// Bumped by every message, answer and departure: waits look again.
    version: u64,
    /// Bumped whenever a local agent joins, leaves or changes what it does:
    /// the Live Share bridge publishes them again.
    roster: u64,
}

impl Run {
    /// Whether this local run's repository root matches `root` (canonicalized).
    /// Fails closed when the run's working folder is unknown (`place == None`).
    fn matches_repo(&self, root: &Path) -> bool {
        self.work.place.as_ref().is_some_and(|place| place.matches_root(root))
    }
}

/// Who a message goes to.
enum Target {
    Channel { name: String, keys: Vec<u64> },
    Direct(Vec<u64>),
}

/// The process-global bus.
pub(crate) struct Hub {
    state: Mutex<State>,
    changed: Condvar,
    /// Dedicated wakeup for [`Hub::wait_roster`] so roster publishers sleep
    /// without 50 ms polling or spurious wakeups during message bursts.
    roster_changed: Condvar,
}

static GLOBAL: LazyLock<Arc<Hub>> = LazyLock::new(Hub::new);

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(State::default()), changed: Condvar::new(), roster_changed: Condvar::new() })
    }

    pub fn global() -> Arc<Self> {
        GLOBAL.clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A session root joins with a run of its own: messages and the board
    /// live in `sessions`' database (in memory without one). `session` is
    /// the session id when it exists already (resume: its board and
    /// messages carry on). Runs on one session store share its bus store,
    /// so messages between them are found on both ends.
    pub fn join_root(self: &Arc<Self>, sessions: Option<Arc<SessionStore>>, session: Option<&str>, emit: Emit) -> Arc<Member> {
        self.join(sessions, session, true, emit)
    }

    /// [`Self::join_root`] for a session another dove process has open:
    /// its agents are running there, so none is marked interrupted and no
    /// task is taken from them here.
    pub fn join_root_beside(self: &Arc<Self>, sessions: Option<Arc<SessionStore>>, session: &str, emit: Emit) -> Arc<Member> {
        self.join(sessions, Some(session), false, emit)
    }

    fn join(self: &Arc<Self>, sessions: Option<Arc<SessionStore>>, session: Option<&str>, recovers: bool, emit: Emit) -> Arc<Member> {
        let mut st = self.lock();
        let slot = sessions.as_ref().map_or(0, |sessions| Arc::as_ptr(sessions) as usize);
        let store = match st.stores.get(&slot).and_then(Weak::upgrade) {
            Some(store) => store,
            None => {
                let store = match sessions.map(Store::sessions) {
                    Some(Ok(store)) => Arc::new(store),
                    Some(Err(error)) => {
                        log::warn!("flock: can't create the bus tables: {error:#}; messages stay in memory");
                        Arc::new(Store::memory())
                    }
                    None => Arc::new(Store::memory()),
                };
                st.stores.retain(|_, weak| weak.strong_count() > 0);
                st.stores.insert(slot, Arc::downgrade(&store));
                store
            }
        };
        st.next += 1;
        let key = st.next;
        let mut name: Arc<str> = ROOT_NAME.into();
        let mut n = 2;
        while st.seats.values().any(|seat| seat.parent.is_none() && seat.name.eq_ignore_ascii_case(&name)) {
            name = format!("{ROOT_NAME}-{n}").into();
            n += 1;
        }
        let resumed = session.is_some();
        let session = session.map_or_else(|| format!("run-{}", uuid::Uuid::now_v7()), str::to_owned);
        let posts = resumed && recovers;
        let recovered = if posts { recover(&store, &session) } else { None };
        // What a crash left there.
        if posts && let Err(error) = store.publish(&session, None) {
            log::warn!("flock: can't take back what the run said of itself: {error:#}");
        }
        let contracts = if resumed { saved_brief(&store, &session) } else { Default::default() };
        let read = contracts.latest_seq();
        let run = Run {
            session,
            store,
            emit,
            channels: BTreeMap::new(),
            recovered,
            notice: None,
            talk: None,
            flow_run: None,
            resumed,
            flow_installed: false,
            isolate_runs: false,
            task_floor: 0,
            message_floor: 0,
            reviver: None,
            left_open: BTreeSet::new(),
            asked: HashMap::new(),
            team: false,
            team_root: None,
            adopt: false,
            conductor: false,
            contracts,
            work: Work::default(),
            posts,
            posted: None,
            side_thread: false,
        };
        // A team run waiting for a store takes this one: ids must be common.
        for team in st.runs.values_mut().filter(|run| run.adopt) {
            team.store = run.store.clone();
            team.adopt = false;
        }
        if run.recovered.is_some() {
            emit_board(&run);
        }
        st.runs.insert(key, run);
        let mut lead = seat(key, name.clone(), "lead".into(), None, "");
        // Its transcript has what was in the brief already.
        lead.last_contract_seq = read;
        let told = lead.told_to_stop.clone();
        st.seats.insert(key, lead);
        if resumed && recovers {
            st.seat_finished(key);
        }
        st.roster += 1;
        drop(st);
        self.changed.notify_all();
        self.roster_changed.notify_all();
        Arc::new(Member {
            hub: self.clone(),
            key,
            name,
            left: AtomicBool::new(false),
            told,
            prompt: OnceLock::new(),
            held: Mutex::default(),
        })
    }

    fn join_child(self: &Arc<Self>, parent: u64, name: &str, role: &str, model: &str, node: Option<NodePath>) -> Arc<Member> {
        let mut st = self.lock();
        let run = st.seats.get(&parent).map_or(0, |seat| seat.run);
        st.next += 1;
        let key = st.next;
        let base = crate::tools::util::sanitize_agent_name(name);
        let mut unique: Arc<str> = base.as_str().into();
        let mut n = 2;
        // Finished agents keep their name: a revived one takes it back.
        while st.seats.values().any(|seat| seat.run == run && seat.presence != Presence::Done && seat.name.eq_ignore_ascii_case(&unique)) {
            unique = format!("{base}-{n}").into();
            n += 1;
        }
        // Back at work: its seat from before the restart goes.
        st.seats.retain(|_, seat| !(seat.run == run && seat.earlier && seat.name.eq_ignore_ascii_case(&unique)));
        let mut seat = seat(run, unique.clone(), role.into(), Some(parent), model);
        seat.node = node;
        let told = seat.told_to_stop.clone();
        st.seats.insert(key, seat);
        st.version += 1;
        st.roster += 1;
        drop(st);
        self.changed.notify_all();
        self.roster_changed.notify_all();
        Arc::new(Member {
            hub: self.clone(),
            key,
            name: unique,
            left: AtomicBool::new(false),
            told,
            prompt: OnceLock::new(),
            held: Mutex::default(),
        })
    }

    /// Seat a revived worker under its exact saved `name`, refusing if a live
    /// seat with that name (case-insensitively) is already running in the run.
    fn try_join_revived(
        self: &Arc<Self>,
        parent: u64,
        name: &str,
        role: &str,
        model: &str,
        node: Option<NodePath>,
    ) -> Result<Arc<Member>, String> {
        let mut st = self.lock();
        let run = st.seats.get(&parent).map_or(0, |seat| seat.run);
        let base = crate::tools::util::sanitize_agent_name(name);
        if let Some(existing) =
            st.seats.values().find(|seat| seat.run == run && seat.presence != Presence::Done && seat.name.eq_ignore_ascii_case(&base))
        {
            return Err(format!("@{} is still running; message it instead.", existing.name));
        }
        st.next += 1;
        let key = st.next;
        let unique: Arc<str> = base.as_str().into();
        // Back at work: its seat from before the restart goes.
        st.seats.retain(|_, seat| !(seat.run == run && seat.earlier && seat.name.eq_ignore_ascii_case(&unique)));
        let mut seat = seat(run, unique.clone(), role.into(), Some(parent), model);
        seat.node = node;
        let told = seat.told_to_stop.clone();
        st.seats.insert(key, seat);
        st.version += 1;
        st.roster += 1;
        drop(st);
        self.changed.notify_all();
        self.roster_changed.notify_all();
        Ok(Arc::new(Member {
            hub: self.clone(),
            key,
            name: unique,
            left: AtomicBool::new(false),
            told,
            prompt: OnceLock::new(),
            held: Mutex::default(),
        }))
    }

    fn leave(&self, key: u64, end: End) {
        let mut st = self.lock();
        let Some((run, is_proxy, is_root)) = st.seats.get(&key).map(|seat| (seat.run, seat.proxy.is_some(), seat.parent.is_none())) else {
            return;
        };
        let mut roster_bumped = false;
        st.incoming_ask_chains.remove(&key);
        for chains in st.incoming_ask_chains.values_mut() {
            chains.retain(|ask| ask.from_seat != key);
        }
        if is_proxy {
            // A teammate's agent: just its seat goes.
            st.seats.remove(&key);
            if let Some(run) = st.runs.get_mut(&run) {
                for members in run.channels.values_mut() {
                    members.remove(&key);
                }
            }
        } else if is_root {
            if let Some(Run { store, session, posted: Some(_), .. }) = st.runs.remove(&run)
                && let Err(error) = store.publish(&session, None)
            {
                log::warn!("flock: can't take back what the run said of itself: {error:#}");
            }
            let gone: HashSet<u64> = st.seats.iter().filter(|(_, seat)| seat.run == run).map(|(k, _)| *k).collect();
            st.seats.retain(|_, seat| seat.run != run);
            st.waiting_on.retain(|(asker_run, _), edges| {
                if *asker_run == run {
                    return false;
                }
                edges.retain(|(_, (target_run, _))| *target_run != run);
                !edges.is_empty()
            });
            st.incoming_ask_chains.retain(|seat_key, _| !gone.contains(seat_key));
            st.reviving.retain(|(revive_run, _)| *revive_run != run);
            st.roster += 1;
            roster_bumped = true;
        } else {
            st.roster += 1;
            roster_bumped = true;
            let Some(seat) = st.seats.get_mut(&key) else { return };
            seat.presence = Presence::Done;
            seat.notify = None;
            seat.pending.clear();
            let name = seat.name.clone();
            let parent = seat.parent;
            let told_to_stop = seat.told_to_stop.load(Ordering::SeqCst);
            // The nearest live ancestor re-checks what it is waiting on (it may
            // be idle with nothing left running; e.g. the lead when a revived
            // grandchild finishes after its direct parent had already ended).
            let mut cursor = parent;
            while let Some(ancestor) = cursor {
                let Some(seat) = st.seats.get(&ancestor) else { break };
                if let Some(notify) = seat.notify.clone() {
                    notify();
                    break;
                }
                cursor = seat.parent;
            }
            // Work it held goes back on the board.
            if let Some(run_state) = st.runs.get(&run) {
                let (store, session) = (&run_state.store, &run_state.session);
                let released = store.claimed_by(session, &name).ok().flatten();
                if let Some(task) = released {
                    let number = parse_task_ref(&task.id).unwrap_or_default();
                    let note = match end {
                        End::Done => format!("Released: @{name} finished without marking it done."),
                        End::Failed | End::Stopped => interrupted_note(&name),
                    };
                    let released = store.set_task(session, number, TaskState::Open, None, Some(&note), now_ms());
                    // Cut off with the session: its own again on Resume.
                    let cut = end == End::Stopped && !told_to_stop;
                    if let Err(error) = released.and_then(|()| if cut { store.task_cut(session, number, &name) } else { Ok(()) }) {
                        log::warn!("flock: can't release {}: {error:#}", task.id);
                    }
                    emit_board(run_state);
                }
                let status = match end {
                    End::Done => "done",
                    End::Failed => "failed",
                    End::Stopped if told_to_stop => "stopped",
                    End::Stopped => "interrupted",
                };
                if let Err(error) = store.agent_ended(session, &name, status, now_ms()) {
                    log::warn!("flock: can't record how @{name} ended: {error:#}");
                }
            }
            st.publish(run);
        }
        st.version += 1;
        drop(st);
        self.changed.notify_all();
        if roster_bumped {
            self.roster_changed.notify_all();
        }
    }

    /// Wait until `check` yields, `deadline` passes or `abort` fires; the
    /// member counts as waiting meanwhile.
    fn wait_for<T>(&self, key: u64, deadline: Instant, abort: &AbortSignal, mut check: impl FnMut(&mut State) -> Option<T>) -> Waited<T> {
        let mut st = self.lock();
        if let Some(seat) = st.seats.get_mut(&key) {
            seat.waiting += 1;
        }
        let mut seen = None;
        let out = loop {
            if seen != Some(st.version) {
                seen = Some(st.version);
                if let Some(found) = check(&mut st) {
                    break Waited::Got(found);
                }
            }
            if abort.is_aborted() {
                break Waited::Aborted;
            }
            let now = Instant::now();
            if now >= deadline {
                break Waited::TimedOut;
            }
            st = self.changed.wait_timeout(st, (deadline - now).min(POLL)).unwrap_or_else(PoisonError::into_inner).0;
        };
        if let Some(seat) = st.seats.get_mut(&key) {
            seat.waiting = seat.waiting.saturating_sub(1);
        }
        out
    }

    /// A local agent changed what it does: the roster is published again.
    fn touch(&self) {
        self.lock().roster += 1;
        self.roster_changed.notify_all();
    }

    // ----- Live Share -----

    /// A run for a bridge's proxy seats (teammates' agents), scoped to the
    /// repository at `root`. It shares the local runs' store, as both ends of
    /// a question must agree on its id; with no local run yet it takes the
    /// first one's.
    pub fn open_team(self: &Arc<Self>, root: &Path) -> u64 {
        let root = canonical_key(root);
        let mut st = self.lock();
        let mut stores: Vec<Arc<Store>> =
            st.runs.values().filter(|run| !run.team && run.matches_repo(&root)).map(|run| run.store.clone()).collect();
        if stores.is_empty() {
            stores.extend(st.runs.values().filter(|run| !run.team).map(|run| run.store.clone()));
        }
        stores.extend(st.stores.values().filter_map(Weak::upgrade));
        let store = stores.iter().find(|store| matches!(***store, Store::Sessions(_))).or(stores.first()).cloned();
        let adopt = store.is_none();
        let store = store.unwrap_or_else(|| Arc::new(Store::memory()));
        st.next += 1;
        let key = st.next;
        let run = Run {
            session: format!("team-{}", uuid::Uuid::now_v7()),
            store,
            emit: Arc::new(|_| {}),
            channels: BTreeMap::new(),
            recovered: None,
            notice: None,
            talk: None,
            flow_run: None,
            resumed: false,
            flow_installed: false,
            isolate_runs: false,
            task_floor: 0,
            message_floor: 0,
            reviver: None,
            left_open: BTreeSet::new(),
            asked: HashMap::new(),
            team: true,
            team_root: Some(root),
            adopt,
            conductor: false,
            contracts: Default::default(),
            work: Work::default(),
            posts: false,
            posted: None,
            side_thread: false,
        };
        st.runs.insert(key, run);
        key
    }

    /// A team run ends: its proxies leave (questions to them fail).
    pub fn close_team(&self, run: u64) {
        let mut st = self.lock();
        if st.runs.get(&run).is_some_and(|run| run.team) {
            let gone: HashSet<u64> = st.seats.iter().filter(|(_, seat)| seat.run == run).map(|(k, _)| *k).collect();
            st.runs.remove(&run);
            st.seats.retain(|_, seat| seat.run != run);
            for chains in st.incoming_ask_chains.values_mut() {
                chains.retain(|ask| !gone.contains(&ask.from_seat));
            }
        }
        st.version += 1;
        drop(st);
        self.changed.notify_all();
    }

    /// A proxy seat for a teammate's agent joins team run `run` as `name`
    /// (`<handle>/<name>`): live, never woken; what is posted to it goes to
    /// `relay`.
    pub fn join_proxy(self: &Arc<Self>, run: u64, name: &str, remote: Remote, relay: Relay) -> Arc<Member> {
        let mut st = self.lock();
        st.next += 1;
        let key = st.next;
        let mut unique: Arc<str> = name.into();
        let mut n = 2;
        while st.seats.values().any(|seat| seat.run == run && seat.name.eq_ignore_ascii_case(&unique)) {
            unique = format!("{name}-{n}").into();
            n += 1;
        }
        let mut seat = seat(run, unique.clone(), remote.role.as_str().into(), None, "");
        seat.presence = Presence::Working;
        seat.wake = false;
        seat.proxy = Some(Proxy { relay, remote });
        let told = seat.told_to_stop.clone();
        st.seats.insert(key, seat);
        st.version += 1;
        drop(st);
        self.changed.notify_all();
        Arc::new(Member {
            hub: self.clone(),
            key,
            name: unique,
            left: AtomicBool::new(false),
            told,
            prompt: OnceLock::new(),
            held: Mutex::default(),
        })
    }

    /// A line for every answerable local lead's next briefing in the repository
    /// at `root`. It wakes nobody: an idle lead sees it with its next turn.
    pub fn notice(&self, root: &Path, text: &str) {
        let root = canonical_key(root);
        let safe = sanitize_notice_text(text);
        let block = format!("<flock-briefing>\nLive Share: {safe}\n</flock-briefing>");
        let mut st = self.lock();
        for run in st.runs.values_mut().filter(|run| !run.team && !run.side_thread && !run.conductor && run.matches_repo(&root)) {
            run.notice = Some(match run.notice.take() {
                Some(earlier) => format!("{earlier}\n{block}"),
                None => block.clone(),
            });
        }
    }

    /// Every live answerable local agent (not teammates', and not unanswerable
    /// Conductor-mode root seats) in the repository at `root`, as teammates see
    /// them, by run and age. Releases the hub mutex before querying SQLite so
    /// `saved_agents` never stalls other threads.
    pub fn local_agents(&self, root: &Path) -> Vec<AgentInfo> {
        struct SeatSnap {
            name: Arc<str>,
            wire_name: String,
            role: Arc<str>,
            lead: bool,
            status: &'static str,
            root_files: Vec<String>,
        }
        struct RunSnap {
            store: Arc<Store>,
            session: String,
            work_ask: String,
            work_now: String,
            seats: Vec<SeatSnap>,
        }
        let root = canonical_key(root);
        let snapshots: Vec<RunSnap> = {
            let st = self.lock();
            let mut runs: Vec<(u64, &Run)> = st
                .runs
                .iter()
                .filter(|(_, run)| !run.team && !run.side_thread && run.matches_repo(&root))
                .map(|(key, run)| (*key, run))
                .collect();
            runs.sort_unstable_by_key(|(key, _)| *key);
            runs.into_iter()
                .map(|(key, run)| {
                    let seats = st
                        .members(key)
                        .into_iter()
                        .filter(|member| st.live(*member) && !st.is_conductor_root(&st.seats[member]))
                        .map(|member| {
                            let seat = &st.seats[&member];
                            let lead = seat.parent.is_none();
                            let wire_name = st.wire_name(member).unwrap_or_else(|| seat.name.to_string());
                            let root_files = if lead { run.work.files_of_in(&seat.name, &root) } else { Vec::new() };
                            SeatSnap {
                                name: seat.name.clone(),
                                wire_name,
                                role: seat.role.clone(),
                                lead,
                                status: status_name(seat),
                                root_files,
                            }
                        })
                        .collect();
                    RunSnap {
                        store: run.store.clone(),
                        session: run.session.clone(),
                        work_ask: run.work.ask.clone(),
                        work_now: run.work.now.clone(),
                        seats,
                    }
                })
                .collect()
        };
        let clipped = |text: &str, max: usize| {
            let text = clip(text, max);
            (!text.is_empty()).then_some(text)
        };
        let mut out = Vec::new();
        for run in snapshots {
            if run.seats.is_empty() {
                continue;
            }
            let saved = run.store.saved_agents(&run.session).unwrap_or_default();
            for seat in run.seats {
                let saved = saved.iter().find(|agent| same_name(&agent.name, &seat.name));
                let (task, activity, files) = match saved {
                    Some(agent) => {
                        (Some(agent.task.trim().to_owned()).filter(|task| !task.is_empty()), agent.activity.clone(), agent.files.clone())
                    }
                    None if seat.lead => (clipped(&run.work_ask, 160), clipped(&run.work_now, 80), seat.root_files),
                    None => (None, None, Vec::new()),
                };
                out.push(AgentInfo {
                    name: seat.wire_name,
                    role: seat.role.to_string(),
                    lead: seat.lead,
                    status: seat.status.to_owned(),
                    task,
                    activity,
                    files,
                });
            }
        }
        out
    }

    /// Fail an active local `ask_agent` for `question` sent through `team_run`
    /// immediately with `reason` (e.g. the remote peer detected an ask cycle
    /// or has no answerable agent to receive it).
    pub fn fail_remote_ask(&self, team_run: u64, question: i64, reason: &str) -> Result<(), String> {
        let mut st = self.lock();
        let run = st.runs.get(&team_run).filter(|run| run.team).ok_or("Live Share session has ended.")?;
        if !run.store.has_recipient_in_session(&run.session, question).map_err(db_error)? {
            return Err(format!("Question #{question} wasn't asked of this Live Share session."));
        }
        let slot = (store_key(run), question);
        if let Some(outcome) = st.asks.get_mut(&slot) {
            *outcome = AskOutcome::Failed(reason.to_owned());
            st.clear_wait_edge(slot);
            st.version += 1;
            drop(st);
            self.changed.notify_all();
            return Ok(());
        }
        Err(format!("Question #{question} is no longer waiting."))
    }

    /// Bumped whenever a local agent joins, leaves or changes what it does.
    pub fn roster_version(&self) -> u64 {
        self.lock().roster
    }

    /// Current bus state version (for testing wait/wakeup idempotency).
    #[cfg(test)]
    pub(crate) fn state_version(&self) -> u64 {
        self.lock().version
    }

    /// Block until the roster version isn't `seen` (the new one) or `stop`
    /// is set (`None`). Sleeps cleanly on `roster_changed` with no polling.
    pub fn wait_roster(&self, seen: u64, stop: &AtomicBool) -> Option<u64> {
        let mut st = self.lock();
        loop {
            if stop.load(Ordering::SeqCst) {
                return None;
            }
            if st.roster != seen {
                return Some(st.roster);
            }
            st = self.roster_changed.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Wake [`Self::wait_roster`] (to see its stop flag).
    pub fn wake_waits(&self) {
        let _st = self.lock();
        self.roster_changed.notify_all();
        self.changed.notify_all();
    }
}

/// Defense-in-depth for notice lines wrapped inside `<flock-briefing>`:
/// strips non-whitespace control characters and neutralizes any briefing tags
/// while keeping normal trusted markup (such as `@carol/<name>`) readable.
fn sanitize_notice_text(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.trim().chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            cleaned.push(' ');
        } else if !ch.is_control() {
            cleaned.push(ch);
        }
    }
    neutralize_tag(&neutralize_tag(&cleaned, "</flock-briefing>"), "<flock-briefing>")
}

fn neutralize_tag(text: &str, tag: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let tag_lower = tag.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(offset) = lower[pos..].find(&tag_lower) {
        let end = pos + offset;
        out.push_str(&text[pos..end]);
        out.push_str("&lt;");
        out.push_str(&text[end + 1..end + tag.len() - 1]);
        out.push_str("&gt;");
        pos = end + tag.len();
    }
    out.push_str(&text[pos..]);
    out
}

enum Waited<T> {
    Got(T),
    TimedOut,
    Aborted,
}

/// Cleans up an active `ask_agent` wait (both `asks` and `waiting_on`) on
/// every exit path, including normal completion, timeout, abort, and panic.
struct AskGuard {
    hub: Arc<Hub>,
    slot: (usize, i64),
    asker: (u64, String),
    active: bool,
}

impl AskGuard {
    fn finish(&mut self, st: &mut State) {
        if self.active {
            self.active = false;
            Self::remove(st, self.slot, &self.asker);
        }
    }

    fn remove(st: &mut State, slot: (usize, i64), asker: &(u64, String)) {
        st.asks.remove(&slot);
        if let Some(edges) = st.waiting_on.get_mut(asker) {
            edges.retain(|(edge_slot, _)| *edge_slot != slot);
            if edges.is_empty() {
                st.waiting_on.remove(asker);
            }
        }
    }
}

impl Drop for AskGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let mut st = self.hub.lock();
            Self::remove(&mut st, self.slot, &self.asker);
        }
    }
}

/// RAII guard for an in-flight `ask_agent` revival thread: clears the
/// `State::reviving` reservation, marks `finished`, bumps `version`, and wakes
/// waiters on drop — even if `reviver` panics or thread spawning fails.
struct ReviveGuard {
    hub: Arc<Hub>,
    key: (u64, String),
    finished: Arc<AtomicBool>,
}

impl Drop for ReviveGuard {
    fn drop(&mut self) {
        {
            let mut st = self.hub.lock();
            st.reviving.remove(&self.key);
            self.finished.store(true, Ordering::SeqCst);
            // (So the asker's wait and any concurrent askers look again.)
            st.version += 1;
        }
        self.hub.changed.notify_all();
    }
}

fn seat(run: u64, name: Arc<str>, role: Arc<str>, parent: Option<u64>, model: &str) -> Seat {
    Seat {
        run,
        name,
        role,
        parent,
        model: model.into(),
        presence: Presence::Starting,
        wake: true,
        notify: None,
        pending: VecDeque::new(),
        waiting: 0,
        mail: 0,
        urgent: 0,
        told_to_stop: Arc::default(),
        node: None,
        alias: None,
        prior_names: Vec::new(),
        proxy: None,
        last_contract_seq: 0,
        overlaps: Vec::new(),
        peers: None,
        briefed: false,
        earlier: false,
    }
}

/// What an agent is doing, in a word.
fn status_name(seat: &Seat) -> &'static str {
    match seat.presence {
        Presence::Done => "done",
        _ if seat.waiting > 0 => "waiting",
        Presence::Starting => "starting",
        Presence::Working => "working",
        Presence::Approval => "waiting for approval",
        Presence::Idle => "idle",
    }
}

/// The note on a task whose holder `name` stopped before finishing it.
fn interrupted_note(name: &str) -> String {
    format!("interrupted: @{name} stopped before finishing")
}

/// A resumed run: agents the restart cut off are `interrupted`, and tasks
/// still claimed (nobody is live yet) go back on the board. The notice for
/// the lead's first briefing, when anything was interrupted.
fn recover(store: &Store, session: &str) -> Option<String> {
    let at = now_ms();
    if let Err(error) = store.interrupt_running(session, at) {
        log::warn!("flock: can't mark interrupted agents: {error:#}");
    }
    let mut freed = Vec::new();
    for task in store.tasks(session).unwrap_or_default() {
        if task.status != TaskState::Claimed {
            continue;
        }
        let holder = task.claimed_by.as_deref().unwrap_or("?");
        let note = interrupted_note(holder);
        let number = parse_task_ref(&task.id).unwrap_or_default();
        match store.set_task(session, number, TaskState::Open, None, Some(&note), at).and_then(|()| store.task_cut(session, number, holder))
        {
            Ok(()) => freed.push(format!("{} \"{}\" (was @{holder})", task.id, task.title)),
            Err(error) => log::warn!("flock: can't release {}: {error:#}", task.id),
        }
    }
    let agents: Vec<SavedAgent> =
        store.saved_agents(session).unwrap_or_default().into_iter().filter(|agent| agent.status == "interrupted").collect();
    if freed.is_empty() && agents.is_empty() {
        return None;
    }
    let mut text = "<flock-briefing>\nThe last run stopped before its agents finished.\n".to_owned();
    if !freed.is_empty() {
        let count = match freed.len() {
            1 => "1 task was".to_owned(),
            n => format!("{n} tasks were"),
        };
        text.push_str(&format!(
            "{count} interrupted when dove stopped and {} open again: {}.\n",
            if freed.len() == 1 { "is" } else { "are" },
            freed.join(", ")
        ));
    }
    if !agents.is_empty() {
        text.push_str(
            "Interrupted agents (revive one with `task` and `resume: \"<name>\"` on an item: it continues its own \
             transcript with your new instruction):\n",
        );
        for agent in &agents {
            text.push_str(&format!("- @{} ({}): {}", agent.name, agent.agent, excerpt(&agent.task, 200)));
            if let Some(activity) = &agent.activity {
                text.push_str(&format!("; last: {activity}"));
            }
            if !agent.files.is_empty() {
                text.push_str(&format!("; changed: {}", agent.files.join(", ")));
            }
            text.push('\n');
        }
    }
    text.push_str("</flock-briefing>");
    Some(text)
}

/// Which database a run's message ids belong to.
fn store_key(run: &Run) -> usize {
    Arc::as_ptr(&run.store) as usize
}

/// A board item in a line: `T-3 "parser"`.
fn item(task: &BoardTask) -> String {
    format!("{} \"{}\"", task.id, clip(&task.title, LOOSE_END_CHARS))
}

fn emit_board(run: &Run) {
    match run.store.tasks_after(&run.session, run.task_floor) {
        Ok(tasks) => (run.emit)(Event::TaskBoard { tasks }),
        Err(error) => log::warn!("flock: can't read the board: {error:#}"),
    }
}

/// A name as written (`@Task1`, `task1`) matches `name`.
fn same_name(name: &str, written: &str) -> bool {
    name.eq_ignore_ascii_case(written.trim().trim_start_matches('@'))
}

/// Whether `name` occupies the root-lead namespace (`Flock` or `Flock-<n>`).
fn is_root_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case(ROOT_NAME) {
        return true;
    }
    name.split_once('-').is_some_and(|(prefix, rest)| {
        prefix.eq_ignore_ascii_case(ROOT_NAME) && !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Live Share wire name for a worker `worker_name` inside the run led by `root_name`.
fn qualify_worker_wire_name(root_name: &str, worker_name: &str) -> String {
    if root_name.eq_ignore_ascii_case(ROOT_NAME) && !is_root_name(worker_name) {
        worker_name.to_owned()
    } else {
        format!("{root_name}/{worker_name}")
    }
}

/// `seat` answers to `written`: its name, or the entry agent's flow name.
fn answers_to(seat: &Seat, written: &str) -> bool {
    same_name(&seat.name, written) || seat.alias.as_deref().is_some_and(|alias| same_name(alias, written))
}

impl State {
    fn seat(&self, key: u64) -> Option<&Seat> {
        self.seats.get(&key)
    }

    /// Canonical wait-graph vertex for `key`: `(run, lowercased name)` so
    /// aliases, case differences, cross-run asks and revivals resolve to one
    /// stable node and remain unaffected by `set_session`.
    fn wait_node(&self, key: u64) -> Option<(u64, String)> {
        let seat = self.seats.get(&key)?;
        Some((seat.run, seat.name.to_ascii_lowercase()))
    }

    /// Whether adding `asker -> target` to `waiting_on` would create a cycle
    /// (2-cycle `A ↔ B` or N-cycle `A → B → … → A`).
    fn would_cycle(&self, asker: &(u64, String), target: &(u64, String)) -> bool {
        let mut stack = vec![target];
        let mut visited = HashSet::new();
        while let Some(node) = stack.pop() {
            if node == asker {
                return true;
            }
            if !visited.insert(node) {
                continue;
            }
            if let Some(edges) = self.waiting_on.get(node) {
                stack.extend(edges.iter().map(|(_, next)| next));
            }
        }
        false
    }

    /// Remove the `waiting_on` edge for `slot`, if still present.
    fn clear_wait_edge(&mut self, slot: (usize, i64)) {
        let mut empty = Vec::new();
        for (asker, edges) in &mut self.waiting_on {
            edges.retain(|(edge_slot, _)| *edge_slot != slot);
            if edges.is_empty() {
                empty.push(asker.clone());
            }
        }
        for asker in empty {
            self.waiting_on.remove(&asker);
        }
    }

    fn run_of(&self, key: u64) -> Result<(&Seat, &Run), String> {
        let seat = self.seats.get(&key).ok_or("You have left the Flock.")?;
        let run = self.runs.get(&seat.run).ok_or("Your Flock run has ended.")?;
        Ok((seat, run))
    }

    /// Seat the agents of `run`, a resumed one, that finished before dove
    /// restarted.
    fn seat_finished(&mut self, run: u64) {
        let Some(Run { store, session, .. }) = self.runs.get(&run) else { return };
        let mut saved = store.saved_agents(session).unwrap_or_default();
        saved.retain(|agent| agent.status == "done");
        let first = self.next + 1;
        self.next += saved.len() as u64;
        let key_of = |name: &str| (first..).zip(&saved).find(|(_, agent)| same_name(&agent.name, name)).map(|(key, _)| key);
        for (key, agent) in (first..).zip(&saved) {
            let parent = agent.parent.as_deref().and_then(key_of).unwrap_or(run);
            let role = agent.role.as_deref().unwrap_or(&agent.agent);
            let mut seat = seat(run, agent.name.as_str().into(), role.into(), Some(parent), "");
            seat.presence = Presence::Done;
            seat.earlier = true;
            seat.node = agent.node.clone();
            self.seats.insert(key, seat);
        }
    }

    /// Everyone in `run`, oldest first.
    fn members(&self, run: u64) -> Vec<u64> {
        let mut keys: Vec<u64> = self.seats.iter().filter(|(_, seat)| seat.run == run).map(|(key, _)| *key).collect();
        keys.sort_unstable();
        keys
    }

    fn live(&self, key: u64) -> bool {
        self.seats.get(&key).is_some_and(|seat| seat.presence != Presence::Done)
    }

    /// Whether `seat` is the unanswerable root of a Conductor-mode flow run.
    fn is_conductor_root(&self, seat: &Seat) -> bool {
        seat.parent.is_none() && self.runs.get(&seat.run).is_some_and(|run| run.conductor)
    }

    /// An agent of `run` is at work.
    fn at_work(&self, run: u64) -> bool {
        self.seats.values().any(|seat| seat.run == run && matches!(seat.presence, Presence::Working | Presence::Approval))
    }

    /// The live agents `key` may message, without its parent and the agents
    /// it started itself.
    fn peers(&self, key: u64) -> Vec<u64> {
        let Some(me) = self.seats.get(&key) else { return Vec::new() };
        let mut keys = self.members(me.run);
        keys.retain(|other| {
            *other != key
                && Some(*other) != me.parent
                && self.seats[other].parent != Some(key)
                && self.live(*other)
                && self.may_talk(key, *other)
        });
        keys
    }

    /// The other local tasks in the project of `run`, those at work first.
    fn neighbors(&self, run: u64) -> Vec<u64> {
        let Some(mine) = self.runs.get(&run) else { return Vec::new() };
        let theirs = |(key, other): &(&u64, &Run)| **key != run && !other.team && !other.side_thread && other.work.same_project(&mine.work);
        let mut keys: Vec<u64> = self.runs.iter().filter(theirs).map(|(key, _)| *key).collect();
        keys.sort_unstable_by_key(|key| (!self.at_work(*key), *key));
        keys
    }

    /// Tell other dove processes what `run` is at work on, where that
    /// changed.
    fn publish(&mut self, run: u64) {
        let (at_work, agents) = (self.at_work(run), self.running(run));
        let Some(run) = self.runs.get_mut(&run).filter(|run| run.posts && !run.side_thread) else { return };
        let posting = if at_work { run.work.posting(agents) } else { None };
        if posting == run.posted {
            return;
        }
        match run.store.publish(&run.session, posting.as_ref()) {
            Ok(()) => run.posted = posting,
            Err(error) => log::warn!("flock: can't tell other doves what the run is doing: {error:#}"),
        }
    }

    /// The tasks at work in the project of `run` in other dove processes.
    fn distant(&self, run: u64) -> Vec<Distant> {
        let Some(run) = self.runs.get(&run) else { return Vec::new() };
        let Some(place) = &run.work.place else { return Vec::new() };
        let mut distant = run.store.distant(&place.project).unwrap_or_else(|error| {
            log::warn!("flock: can't read what other doves are doing: {error:#}");
            Vec::new()
        });
        // (This chat itself, open there too.)
        distant.retain(|task| task.session != run.session);
        distant
    }

    /// How many live agents the lead of `run` has.
    fn running(&self, run: u64) -> usize {
        self.members(run).into_iter().filter(|key| *key != run && self.live(*key)).count()
    }

    /// Another task (a run, whose key is its lead's) as `run`'s agents read
    /// of it.
    fn neighbor_line(&self, run: u64, other: u64) -> Option<String> {
        let (lead, other_run) = (self.seats.get(&other)?, self.runs.get(&other)?);
        let who = if other_run.conductor {
            format!("a conductor flow, {}", status_name(lead))
        } else {
            format!("@{}, {}", lead.name, status_name(lead))
        };
        Some(task_line(&who, self.running(other), &other_run.work, &self.runs.get(&run)?.work))
    }

    /// Those of `distant`, as `run`'s agents read of them; empty for none.
    fn distant_lines(&self, run: u64, distant: &[Distant]) -> String {
        let Some(mine) = self.runs.get(&run).filter(|_| !distant.is_empty()) else { return String::new() };
        let mut text = "At work in this project from another dove or the `flock` command (you can't message these: tell the user \
                        if your changes would meet theirs):\n"
            .to_owned();
        text.extend(distant.iter().take(NEIGHBORS_SHOWN).map(|task| task_line("a task", task.agents, &task.work, &mine.work)));
        text
    }

    /// The live agent `name` of the run whose session is `session` (a worker
    /// of another run too), matching current name first and then prior proxy
    /// names kept across mid-session handle renames.
    fn seat_named(&self, session: &str, name: &str) -> Option<u64> {
        let (run, _) = self.runs.iter().find(|(_, run)| run.session == session)?;
        let members = self.members(*run);
        members.iter().copied().find(|key| self.live(*key) && same_name(&self.seats[key].name, name)).or_else(|| {
            members.into_iter().find(|key| self.live(*key) && self.seats[key].prior_names.iter().any(|old| same_name(old, name)))
        })
    }

    /// Unique, lifetime-stable wire name for a local seat on Live Share:
    /// - root seats keep their bus name (`Flock`, `Flock-2`, …);
    /// - workers of the primary `Flock` root keep their bus name (`Worker1`),
    ///   unless the worker's name collides with the `Flock` / `Flock-<n>` root
    ///   namespace (in which case it is qualified as `Flock/<name>`);
    /// - workers of any secondary root (`Flock-2`, …) are qualified as
    ///   `<root>/<name>` (e.g. `Flock-2/Worker1`).
    fn wire_name(&self, key: u64) -> Option<String> {
        let seat = self.seats.get(&key)?;
        if seat.proxy.is_some() || seat.parent.is_none() {
            return Some(seat.name.to_string());
        }
        let root_name = self.seats.get(&seat.run).map(|root| root.name.as_ref()).unwrap_or(ROOT_NAME);
        Some(qualify_worker_wire_name(root_name, &seat.name))
    }

    /// Where a teammate's mail for `name` goes within the repository of
    /// `team_run`: the live local agent matching `name` by wire name (or
    /// explicit `<root>/<worker>`), else its owning lead when `<root>` is live
    /// in this repository, else the local leads of this repository. Never
    /// reaches runs in other repositories or unanswerable Conductor-mode roots.
    fn local_target(&self, team_run: u64, name: &str) -> Result<Vec<u64>, String> {
        let team_root =
            self.runs.get(&team_run).and_then(|run| run.team_root.as_deref()).ok_or("Live Share bridge has no repository root.")?;
        let mut local: Vec<u64> = self
            .seats
            .iter()
            .filter(|(_, seat)| {
                seat.presence != Presence::Done
                    && seat.proxy.is_none()
                    && !self.is_conductor_root(seat)
                    && self.runs.get(&seat.run).is_some_and(|run| !run.team && !run.side_thread && run.matches_repo(team_root))
            })
            .map(|(key, _)| *key)
            .collect();
        local.sort_unstable();
        let bare = name.trim().trim_start_matches('@');
        let by_wire: Vec<u64> =
            local.iter().copied().filter(|&key| self.wire_name(key).is_some_and(|wire| same_name(&wire, bare))).collect();
        if let [key] = by_wire[..] {
            return Ok(vec![key]);
        }
        if let Some((root_part, worker_part)) = bare.split_once('/') {
            let qualified: Vec<u64> = local
                .iter()
                .copied()
                .filter(|&key| {
                    let seat = &self.seats[&key];
                    seat.parent.is_some()
                        && same_name(&seat.name, worker_part)
                        && self.seats.get(&seat.run).is_some_and(|root| same_name(&root.name, root_part))
                })
                .collect();
            if let [key] = qualified[..] {
                return Ok(vec![key]);
            }
            let owner_lead: Vec<u64> = local
                .iter()
                .copied()
                .filter(|&key| self.seats[&key].parent.is_none() && same_name(&self.seats[&key].name, root_part))
                .collect();
            if let [lead] = owner_lead[..] {
                return Ok(vec![lead]);
            }
        }
        let leads: Vec<u64> = local.iter().copied().filter(|key| self.seats[key].parent.is_none()).collect();
        if leads.is_empty() {
            if local.is_empty() {
                return Err("No agent is running in this repository on this dove.".into());
            }
            let names: Vec<String> = local.iter().map(|key| format!("@{}", self.seats[key].name)).collect();
            return Err(format!("No lead agent is running in this repository on this dove; active agents: {}.", names.join(", ")));
        }
        Ok(leads)
    }

    /// Whether a Live Share proxy seat `seat` belongs to the same repository
    /// as `run`. Non-proxy seats are always visible as local roots.
    fn proxy_visible_to(&self, viewer_run: u64, seat: &Seat) -> bool {
        if seat.proxy.is_none() {
            return true;
        }
        let Some(team_root) = self.runs.get(&seat.run).and_then(|run| run.team_root.as_deref()) else {
            return false;
        };
        self.runs.get(&viewer_run).is_some_and(|run| run.matches_repo(team_root))
    }

    /// Upstream canonical `ask_chain` entries of agents waiting directly or
    /// transitively on `asker` (including unanswered remote questions held by
    /// `asker` or its local waiters).
    fn collect_upstream_chain(&self, asker: u64) -> Vec<String> {
        let Some(start) = self.wait_node(asker) else {
            return Vec::new();
        };
        let now = Instant::now();
        let mut queue = VecDeque::from([start.clone()]);
        let mut visited = HashSet::from([start]);
        let mut chain = Vec::new();
        while let Some(node) = queue.pop_front() {
            for (&seat_key, seat) in &self.seats {
                if seat.run == node.0
                    && seat.name.eq_ignore_ascii_case(&node.1)
                    && let Some(asks) = self.incoming_ask_chains.get(&seat_key)
                {
                    for ask in asks {
                        if now.duration_since(ask.received_at) <= ASK_CHAIN_TTL {
                            for entry in &ask.chain {
                                if chain.len() >= MAX_ASK_CHAIN {
                                    return chain;
                                }
                                if !chain.contains(entry) {
                                    chain.push(entry.clone());
                                }
                            }
                        }
                    }
                }
            }
            for (waiter, edges) in &self.waiting_on {
                if edges.iter().any(|(_, waited_on)| waited_on == &node) && visited.insert(waiter.clone()) {
                    queue.push_back(waiter.clone());
                }
            }
        }
        chain
    }

    /// Whether delivering a remote `Question` carrying `incoming_chain` to
    /// local seat `target` would form a cycle via `waiting_on` edges or
    /// `my_peer_id`. A seat that is not currently waiting (`!waiting_on`)
    /// cannot close a cycle.
    fn detect_remote_cycle(&self, target: u64, incoming_chain: &[String], my_peer_id: Option<&str>) -> Option<String> {
        let target_node = self.wait_node(target)?;
        if !self.waiting_on.contains_key(&target_node) {
            return None;
        }
        let target_name = self.wire_name(target)?;
        if let Some(me) = my_peer_id {
            let self_id = canonical_agent_id(me, &target_name);
            if incoming_chain.iter().any(|entry| entry == &self_id) {
                return Some(format!("Ask cycle detected: @{target_name} is already waiting in this ask chain."));
            }
        }
        let mut stack = vec![target_node];
        let mut visited = HashSet::new();
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            let Some(edges) = self.waiting_on.get(&cur) else {
                continue;
            };
            for (_, next) in edges {
                for (&seat_key, seat) in &self.seats {
                    if seat.run == next.0 && seat.name.eq_ignore_ascii_case(&next.1) {
                        if let Some(proxy) = &seat.proxy {
                            let remote_id = canonical_agent_id(&proxy.remote.peer_id, &proxy.remote.agent);
                            if incoming_chain.iter().any(|entry| entry == &remote_id) {
                                return Some(format!("Ask cycle detected: @{target_name} is already waiting on @{}.", seat.name));
                            }
                        } else if let Some(me) = my_peer_id {
                            let seat_wire = self.wire_name(seat_key).unwrap_or_else(|| seat.name.to_string());
                            let local_id = canonical_agent_id(me, &seat_wire);
                            if incoming_chain.iter().any(|entry| entry == &local_id) {
                                return Some(format!(
                                    "Ask cycle detected: @{target_name} is waiting on @{seat_wire}, which is already in this ask chain."
                                ));
                            }
                        }
                    }
                }
                stack.push(next.clone());
            }
        }
        None
    }

    /// `key` is below `ancestor` (its child, grandchild, ...).
    fn descends_from(&self, key: u64, ancestor: u64) -> bool {
        let mut parent = self.seats.get(&key).and_then(|seat| seat.parent);
        while let Some(at) = parent {
            if at == ancestor {
                return true;
            }
            parent = self.seats.get(&at).and_then(|seat| seat.parent);
        }
        false
    }

    /// `key` was told to stop on purpose: `stopped` in the store from now
    /// on (its own end says how it ended, if it gets to: done, failed or
    /// stopped), so that it never reopens as cut off by dove's closing.
    fn tell_to_stop(&mut self, key: u64) {
        let Some(seat) = self.seats.get_mut(&key) else { return };
        seat.told_to_stop.store(true, Ordering::SeqCst);
        if seat.proxy.is_some() || seat.parent.is_none() {
            return;
        }
        let (run, name) = (seat.run, seat.name.clone());
        if let Some(run) = self.runs.get(&run)
            && let Err(error) = run.store.agent_ended(&run.session, &name, "stopped", now_ms())
        {
            log::warn!("flock: can't record that @{name} was stopped: {error:#}");
        }
    }

    /// A lead: the orchestrator, or an agent that spawned workers.
    fn is_lead(&self, key: u64) -> bool {
        self.seats.get(&key).is_some_and(|seat| seat.parent.is_none()) || self.seats.values().any(|seat| seat.parent == Some(key))
    }

    /// Whether `from` may address `to` in its run's Flock flow: parents and
    /// children always, others over a can-talk wire; anyone without a flow
    /// policy (the built-in flow) or across runs.
    fn may_talk(&self, from: u64, to: u64) -> bool {
        let (Some(me), Some(them)) = (self.seats.get(&from), self.seats.get(&to)) else { return true };
        if me.run != them.run {
            return true;
        }
        let Some(policy) = self.runs.get(&me.run).and_then(|run| run.talk.as_ref()) else { return true };
        let kin = if me.parent == Some(to) || them.parent == Some(from) { Kin::ParentOrChild } else { Kin::Other };
        policy.allows(me.node.as_ref(), them.node.as_ref(), kin)
    }

    /// Whether `reader` may hear from `speaker` (by bus name) in its run:
    /// always when the run has no [`TalkPolicy`], otherwise only when some
    /// seat of `speaker` in the run satisfies [`Self::may_talk`] toward
    /// `reader`.
    fn may_hear(&self, reader: u64, speaker: &str) -> bool {
        let Ok((me, run)) = self.run_of(reader) else { return false };
        if run.talk.is_none() {
            return true;
        }
        self.members(me.run).iter().any(|key| same_name(&self.seats[key].name, speaker) && self.may_talk(*key, reader))
    }

    /// Whether `reader` may hear from `speaker`, or `speaker` is `reader` itself.
    fn may_hear_or_self(&self, reader: u64, speaker: &str) -> bool {
        let Some(me) = self.seats.get(&reader) else { return false };
        same_name(&me.name, speaker) || self.may_hear(reader, speaker)
    }

    /// Whether `task` (created by `created_by`) is visible to `reader` under
    /// the run's [`TalkPolicy`].
    fn task_visible(&self, reader: u64, task: &BoardTask, created_by: &str) -> bool {
        self.may_hear_or_self(reader, created_by) && task.claimed_by.as_deref().is_none_or(|holder| self.may_hear_or_self(reader, holder))
    }

    /// Normalized lowercased names of seats in `reader`'s run from which
    /// `reader` may hear (including `reader` itself), or `None` when the run
    /// has no [`TalkPolicy`].
    fn hearable_names(&self, reader: u64) -> Result<Option<HashSet<String>>, String> {
        let (me, run) = self.run_of(reader)?;
        if run.talk.is_none() {
            return Ok(None);
        }
        let mut names = HashSet::new();
        names.insert(norm_name(&me.name));
        for key in self.members(me.run) {
            if self.may_talk(key, reader) {
                names.insert(norm_name(&self.seats[&key].name));
            }
        }
        Ok(Some(names))
    }
}

fn norm_name(name: &str) -> String {
    name.trim().trim_start_matches('@').to_ascii_lowercase()
}

/// The board tasks visible under `hearable` after `task_floor` (all of them
/// when `None`, else only those created and, when claimed, held by speakers in
/// `hearable`).
fn visible_tasks_from(store: &Store, session: &str, task_floor: i64, hearable: Option<&HashSet<String>>) -> anyhow::Result<Vec<BoardTask>> {
    let Some(hearable) = hearable else {
        return store.tasks_after(session, task_floor);
    };
    let rows = store.tasks_with_creator_after(session, task_floor)?;
    Ok(rows
        .into_iter()
        .filter(|(task, created_by)| {
            hearable.contains(&norm_name(created_by))
                && task.claimed_by.as_deref().is_none_or(|holder| hearable.contains(&norm_name(holder)))
        })
        .map(|(task, _)| task)
        .collect())
}

impl State {
    /// Isolate `run_key` for a new flow run or a flow switch:
    /// - Clears `#brief` / contract ledger (keeping `next_seq` monotonic so
    ///   retained seats like the session root never miss newer entries).
    /// - Advances board task and intra-session message watermarks so prior-run
    ///   tasks and messages are hidden while SQLite history stays intact.
    /// - Removes prior-run non-root `Done` seats (and their stale flow `node`
    ///   IDs) that have no live descendants, preventing roster accumulation,
    ///   cross-run `ask_agent` revivals, and `TalkPolicy` node-ID collisions.
    /// - Clears per-run channels, ask counters, `left_open`, `recovered`,
    ///   root intra-session pending mail/overlaps, and per-run `work` state.
    fn isolate_run(&mut self, run_key: u64) {
        let (store, session, message_floor, board_changed, latest_contract_seq) = {
            let Some(run) = self.runs.get_mut(&run_key) else { return };
            let next_task_floor = run.store.max_task_number(&run.session).unwrap_or(run.task_floor).max(run.task_floor);
            let next_message_floor = run.store.max_message_id(&run.session).unwrap_or(run.message_floor).max(run.message_floor);
            let board_changed = next_task_floor != run.task_floor;
            run.task_floor = next_task_floor;
            run.message_floor = next_message_floor;
            run.contracts.clear();
            run.asked.clear();
            run.channels.clear();
            run.left_open.clear();
            run.recovered = None;
            run.work.clear_run();
            (run.store.clone(), run.session.clone(), next_message_floor, board_changed, run.contracts.latest_seq())
        };
        let live_keys: Vec<u64> =
            self.seats.iter().filter(|(_, seat)| seat.run == run_key && seat.presence != Presence::Done).map(|(key, _)| *key).collect();
        let removed: HashSet<u64> = self
            .seats
            .iter()
            .filter(|(key, seat)| {
                seat.run == run_key
                    && seat.parent.is_some()
                    && seat.presence == Presence::Done
                    && !live_keys.iter().any(|live| self.descends_from(*live, **key))
            })
            .map(|(key, _)| *key)
            .collect();
        for key in &removed {
            self.seats.remove(key);
            self.incoming_ask_chains.remove(key);
        }
        if !removed.is_empty() {
            for chains in self.incoming_ask_chains.values_mut() {
                chains.retain(|ask| !removed.contains(&ask.from_seat));
            }
        }
        for seat in self.seats.values_mut().filter(|seat| seat.run == run_key) {
            seat.last_contract_seq = latest_contract_seq;
            if seat.parent.is_none() {
                seat.briefed = false;
                seat.overlaps.clear();
                if message_floor > 0 && !seat.pending.is_empty() {
                    seat.pending.retain(|id| !store.is_session_message_at_or_before(&session, *id, message_floor));
                }
            }
        }
        if board_changed && let Some(run) = self.runs.get(&run_key) {
            emit_board(run);
        }
        self.publish(run_key);
        self.version += 1;
    }

    /// `written`, one name, is an agent of `from`'s run that finished its
    /// work (not one that was stopped, failed or declined) and that `from`
    /// may ask (in a user's flow, over a can-talk wire), with no live agent
    /// of that name: its seat, the run's reviver and what to revive it with.
    fn finished_peer(&self, from: u64, written: &str) -> Option<(u64, Reviver, Revive)> {
        let me = self.seats.get(&from)?;
        let run = self.runs.get(&me.run)?;
        let reviver = run.reviver.clone()?;
        let in_run = self.members(me.run);
        let named: Vec<u64> = in_run.into_iter().filter(|key| answers_to(&self.seats[key], written)).collect();
        if named.iter().any(|key| self.live(*key)) {
            return None;
        }
        let key = *named.last()?;
        let seat = &self.seats[&key];
        let node = seat.node.clone();
        if seat.proxy.is_some() || run.talk.as_ref().is_some_and(|policy| !policy.allows(me.node.as_ref(), node.as_ref(), Kin::Other)) {
            return None;
        }
        let saved = run.store.saved_agents(&run.session).ok()?;
        if !saved.iter().any(|agent| same_name(&agent.name, &seat.name) && agent.status == "done") {
            return None;
        }
        let revive = Revive { name: seat.name.clone(), node, asker: me.name.clone(), question: 0, body: String::new() };
        Some((key, reviver, revive))
    }

    /// One more question from `from` to `to` over their can-talk wire: an
    /// error once the wire's "at most" is reached this flow run.
    fn count_ask(&mut self, from: u64, to: u64) -> Result<(), String> {
        let (Some(me), Some(them)) = (self.seats.get(&from), self.seats.get(&to)) else { return Ok(()) };
        let (Some(asker), Some(asked)) = (me.node.clone(), them.node.clone()) else { return Ok(()) };
        if me.run != them.run {
            return Ok(());
        }
        let name = them.alias.clone().unwrap_or_else(|| them.name.clone());
        let Some(run) = self.runs.get_mut(&me.run) else { return Ok(()) };
        let Some(limit) = run.talk.as_ref().and_then(|policy| policy.ask_limit(&asker, &asked)) else { return Ok(()) };
        let asked = run.asked.entry((asker, asked)).or_default();
        if *asked >= limit {
            let times = if limit == 1 { "once".to_owned() } else { format!("{limit} times") };
            return Err(format!("You've asked @{name} {times} this run, as often as this flow lets you; go on with what you have."));
        }
        *asked += 1;
        Ok(())
    }

    /// "@X isn't someone you can talk to in this flow. You can reach: …"
    fn refusal(&self, from: u64, address: &str) -> String {
        format!("{address} isn't someone you can talk to in this flow. You can reach: {}.", self.reach(from))
    }

    /// Whom `from` can reach in its run: `@parent`, then the others by name.
    fn reach(&self, from: u64) -> String {
        let me = self.seats.get(&from);
        let parent = me.and_then(|me| me.parent);
        let mut reach: Vec<String> = Vec::new();
        if parent.is_some_and(|parent| self.live(parent)) {
            reach.push("@parent".to_owned());
        }
        for key in me.map(|me| self.members(me.run)).unwrap_or_default() {
            if key != from && Some(key) != parent && self.live(key) && self.may_talk(from, key) {
                reach.push(format!("@{}", self.seats[&key].alias.as_ref().unwrap_or(&self.seats[&key].name)));
            }
        }
        if reach.is_empty() { "nobody yet".to_owned() } else { reach.join(", ") }
    }

    /// `to` (one address) for `from`: agents in its run by name, then by
    /// role, then other runs' roots by name. `filtered`: only those its
    /// flow lets it reach (the user, writing as the lead, isn't filtered).
    fn resolve_one(&self, from: u64, written: &str, filtered: bool) -> Result<Vec<u64>, String> {
        let me = self.seats.get(&from).ok_or("You have left the Flock.")?;
        let address = written.trim();
        let bare = address.trim_start_matches('@');
        match address.to_ascii_lowercase().as_str() {
            "@parent" | "parent" => {
                let parent = me.parent.ok_or("You are the orchestrator of this run: you have no parent.")?;
                if !self.live(parent) {
                    return Err("Your parent has finished.".into());
                }
                return Ok(vec![parent]);
            }
            "@children" | "children" => {
                let children: Vec<u64> =
                    self.members(me.run).into_iter().filter(|key| self.seats[key].parent == Some(from) && self.live(*key)).collect();
                if children.is_empty() {
                    return Err("You have no live workers (spawn them with `task`).".into());
                }
                return Ok(children);
            }
            _ => {}
        }
        let in_run = self.members(me.run);
        // A live agent first, then the newest finished seat: a revived agent
        // leaves older `Done` seats behind under the same name.
        let named = |live: bool| in_run.iter().rfind(|key| self.live(**key) == live && answers_to(&self.seats[*key], bare));
        if let Some(key) = named(true).or_else(|| named(false)) {
            let seat = &self.seats[key];
            if filtered && !self.may_talk(from, *key) {
                return Err(self.refusal(from, &format!("@{}", seat.name)));
            }
            if seat.presence == Presence::Done {
                let name = &seat.name;
                let mut ways = Vec::new();
                if self.finished_peer(from, bare).is_some() {
                    ways.push("`ask_agent` brings it back to answer a question".to_owned());
                }
                if self.runs.get(&me.run).is_some_and(|run| run.talk.is_none()) {
                    ways.push(match seat.parent.filter(|parent| *parent != from).and_then(|parent| self.seat(parent)) {
                        Some(lead) => format!("@{} can give it more work", lead.name),
                        None => format!("`task` with `resume: \"{name}\"` gives it more work"),
                    });
                }
                if ways.is_empty() {
                    ways.push("message @parent or a live peer instead (`agents` lists them)".to_owned());
                }
                return Err(format!("@{name} has finished (it yielded), so it can't receive messages; {}.", ways.join("; ")));
            }
            return Ok(vec![*key]);
        }
        if address.starts_with('@') {
            let by_role: Vec<u64> =
                in_run.iter().copied().filter(|key| *key != from && self.live(*key) && same_name(&self.seats[key].role, bare)).collect();
            let reachable: Vec<u64> = by_role.iter().copied().filter(|key| !filtered || self.may_talk(from, *key)).collect();
            if !reachable.is_empty() {
                return Ok(reachable);
            }
            if !by_role.is_empty() {
                return Err(self.refusal(from, address));
            }
        }
        let roots: Vec<u64> = self
            .seats
            .iter()
            .filter(|(_, seat)| {
                seat.parent.is_none()
                    && seat.run != me.run
                    && !self.is_conductor_root(seat)
                    && self.proxy_visible_to(me.run, seat)
                    && same_name(&seat.name, bare)
            })
            .map(|(key, _)| *key)
            .collect();
        if let [root] = roots[..] {
            return Ok(vec![root]);
        }
        // A teammate's agents (Live Share): `@alice` is her lead.
        let (handle, agent) = bare.split_once('/').map_or((bare, None), |(handle, agent)| (handle, Some(agent)));
        let mut theirs: Vec<u64> = self
            .seats
            .iter()
            .filter(|(_, seat)| {
                seat.run != me.run
                    && self.proxy_visible_to(me.run, seat)
                    && seat.proxy.as_ref().is_some_and(|proxy| proxy.remote.handle.eq_ignore_ascii_case(handle))
            })
            .map(|(key, _)| *key)
            .collect();
        theirs.sort_unstable();
        if !theirs.is_empty() {
            let lead = |key: &u64| self.seats[key].proxy.as_ref().is_some_and(|proxy| proxy.remote.lead);
            let names = |keys: &[u64]| keys.iter().map(|key| format!("@{}", self.seats[key].name)).collect::<Vec<_>>().join(", ");
            if agent.is_none() {
                let leads: Vec<u64> = theirs.iter().copied().filter(lead).collect();
                match leads[..] {
                    [one] => return Ok(vec![one]),
                    [] => {}
                    _ => return Err(format!("@{handle} has several leads: {}; name one.", names(&leads))),
                }
            }
            return Err(format!("@{handle} has no live agent `{address}`. Theirs: {}.", names(&theirs)));
        }
        let known: Vec<String> = in_run
            .iter()
            .filter(|key| **key != from && self.live(**key) && (!filtered || self.may_talk(from, **key)))
            .map(|key| format!("@{}", self.seats[key].alias.as_ref().unwrap_or(&self.seats[key].name)))
            .collect();
        Err(format!(
            "No agent `{address}` in this run. Live: {}; also @parent, @children, @<role>, #flock.",
            if known.is_empty() { "nobody else".to_owned() } else { known.join(", ") }
        ))
    }

    /// `keys` of channel `name` that `from` may reach (all of them
    /// unfiltered); refused when it reaches none of them.
    fn channel_keys(&self, from: u64, name: &str, keys: Vec<u64>, filtered: bool) -> Result<Vec<u64>, String> {
        if !filtered || keys.is_empty() {
            return Ok(keys);
        }
        let reachable: Vec<u64> = keys.into_iter().filter(|key| self.may_talk(from, *key)).collect();
        if reachable.is_empty() {
            return Err(format!("Nobody in {name} is someone you can talk to in this flow. You can reach: {}.", self.reach(from)));
        }
        Ok(reachable)
    }

    /// `to` for `from`: a channel, or one or more comma-separated agents.
    /// `members` create or extend a `#team` channel (leads only).
    /// `filtered`: only whom its flow lets it reach.
    fn resolve(&mut self, from: u64, to: &str, members: &[String], filtered: bool) -> Result<Target, String> {
        let to = to.trim();
        if to.is_empty() {
            return Err("Say who it is for: `to` is an agent, @parent, @children, @<role>, #flock or #<channel>.".into());
        }
        let run = self.seats.get(&from).ok_or("You have left the Flock.")?.run;
        let lower = to.to_ascii_lowercase();
        if matches!(lower.as_str(), "#flock" | "@all" | "#all") {
            if !members.is_empty() {
                return Err("#flock always has everyone; `members` is for team channels.".into());
            }
            let keys = self.members(run).into_iter().filter(|key| *key != from && self.live(*key)).collect();
            let keys = self.channel_keys(from, FLOCK_CHANNEL, keys, filtered)?;
            return Ok(Target::Channel { name: FLOCK_CHANNEL.into(), keys });
        }
        if let Some(channel) = lower.strip_prefix('#') {
            let valid = !channel.is_empty() && channel.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !valid {
                return Err("Channel names are letters, digits, `-` and `_` (`#ui-team`).".into());
            }
            let name = format!("#{channel}");
            if !members.is_empty() {
                if !self.is_lead(from) {
                    return Err("Only the orchestrator or a lead (an agent with workers) creates or extends channels.".into());
                }
                let mut added = BTreeSet::from([from]);
                for member in members {
                    for key in self.resolve_one(from, member, filtered)? {
                        if self.seats[&key].run != run {
                            return Err(format!("@{} is in another run; channels are per run.", self.seats[&key].name));
                        }
                        added.insert(key);
                    }
                }
                let Some(run_state) = self.runs.get_mut(&run) else { return Err("Your Flock run has ended.".into()) };
                run_state.channels.entry(name.clone()).or_default().extend(added);
            }
            let Some(channel_members) = self.runs.get(&run).and_then(|run| run.channels.get(&name)) else {
                let known: Vec<&str> = self.runs.get(&run).map(|run| run.channels.keys().map(String::as_str).collect()).unwrap_or_default();
                return Err(format!(
                    "No channel {name}. Channels: #flock{}. A lead creates one by posting to it with `members`.",
                    known.iter().map(|c| format!(", {c}")).collect::<String>()
                ));
            };
            if !channel_members.contains(&from) {
                return Err(format!("You aren't in {name}; ask its lead to add you."));
            }
            let keys = channel_members.iter().copied().filter(|key| *key != from && self.live(*key)).collect();
            let keys = self.channel_keys(from, &name, keys, filtered)?;
            return Ok(Target::Channel { name, keys });
        }
        if !members.is_empty() {
            return Err("`members` only applies when posting to a #channel.".into());
        }
        let mut keys = Vec::new();
        for part in to.split(',').map(str::trim).filter(|part| !part.is_empty()) {
            for key in self.resolve_one(from, part, filtered)? {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        keys.retain(|key| *key != from);
        if keys.is_empty() {
            return Err("That's you; message someone else.".into());
        }
        Ok(Target::Direct(keys))
    }
}

/// One agent's membership: what its tools and its loop use. Leaving (or
/// dropping it) takes it off the bus.
pub(crate) struct Member {
    hub: Arc<Hub>,
    key: u64,
    name: Arc<str>,
    left: AtomicBool,
    /// Its seat's `told_to_stop`.
    told: Arc<AtomicBool>,
    /// Its system-prompt block, built once: the system prompt stays
    /// byte-identical for the whole session (prompt caching).
    prompt: OnceLock<String>,
    /// Whether its end waits for its `task` call ([`Member::hold`]).
    held: Mutex<Held>,
}

impl Drop for Member {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Member {
    /// This member's bus name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// This member's unique, lifetime-stable wire name for Live Share
    /// (`Flock`, `Flock-2`, `Worker1`, or `Flock-2/Worker1`).
    pub(crate) fn wire_name(&self) -> String {
        self.hub.lock().wire_name(self.key).unwrap_or_else(|| self.name.to_string())
    }

    /// A worker of this agent joins, before it starts: a copy of flow node
    /// `node` when it is one.
    pub fn join_child(&self, name: &str, role: &str, model: &str, node: Option<NodePath>) -> Arc<Member> {
        self.hub.join_child(self.key, name, role.trim().trim_start_matches('@'), model, node)
    }

    /// A revived worker of this agent rejoins under its saved `name`, failing
    /// if a live seat with that name is already running in the run.
    #[cfg(test)]
    pub fn try_join_revived(&self, name: &str, role: &str, model: &str, node: Option<NodePath>) -> Result<Arc<Member>, String> {
        self.try_join_revived_under(None, name, role, model, node)
    }

    /// Like [`Self::try_join_revived`], seating the revived worker under
    /// `parent_name` in the same run when given (used when reviving an ended
    /// grandchild from the lead so it keeps its original parent seat on the
    /// bus). Falls back to `self` when `parent_name` is `None` or has no seat
    /// in this run.
    pub fn try_join_revived_under(
        &self,
        parent_name: Option<&str>,
        name: &str,
        role: &str,
        model: &str,
        node: Option<NodePath>,
    ) -> Result<Arc<Member>, String> {
        let parent_key = match parent_name {
            None => self.key,
            Some(parent_name) => {
                let st = self.hub.lock();
                st.seats
                    .get(&self.key)
                    .map(|seat| seat.run)
                    .and_then(|run| {
                        let members = st.members(run);
                        members
                            .iter()
                            .rev()
                            .copied()
                            .find(|key| st.live(*key) && same_name(&st.seats[key].name, parent_name))
                            .or_else(|| members.iter().rev().copied().find(|key| same_name(&st.seats[key].name, parent_name)))
                    })
                    .unwrap_or(self.key)
            }
        };
        self.hub.try_join_revived(parent_key, name, role.trim().trim_start_matches('@'), model, node)
    }

    /// Whether this root's run is in Conductor mode (runs no entry model and
    /// discards `Inbox::Flock`, so its root seat is not advertised as an
    /// answerable lead over Live Share or cross-run messaging). Switching back
    /// to `false` restores the root seat and wakes Live Share roster publishers.
    pub fn set_conductor(&self, conductor: bool) {
        let changed = {
            let mut st = self.hub.lock();
            let Some(run) = st.seats.get(&self.key).filter(|seat| seat.parent.is_none()).map(|seat| seat.run) else {
                return;
            };
            let Some(run) = st.runs.get_mut(&run) else {
                return;
            };
            if run.conductor == conductor {
                false
            } else {
                run.conductor = conductor;
                st.roster += 1;
                st.version += 1;
                true
            }
        };
        if changed {
            self.hub.changed.notify_all();
            self.hub.roster_changed.notify_all();
        }
    }

    /// This root's Flock flow: the node it is (the entry agent's; `None`:
    /// the conductor), the name its node's copies would have (`Analyst1`:
    /// a user's flow's entry agent answers to it as well as to its own),
    /// who may talk to whom in its run (`None`: anyone), and whether each
    /// flow run isolates bus state from previous runs (`true` for custom
    /// flows, `false` for the built-in Default team).
    ///
    /// Switching flows isolates prior-flow `#brief`, board tasks, messages,
    /// channels, and finished seats so nothing from the old flow leaks into
    /// the new one.
    pub fn set_flow(&self, node: Option<NodePath>, alias: Option<String>, talk: Option<Arc<TalkPolicy>>, isolate_runs: bool) {
        let mut st = self.hub.lock();
        let Some(seat) = st.seats.get_mut(&self.key) else { return };
        seat.node = node;
        seat.alias = alias.map(Arc::from);
        let run_key = seat.run;
        let should_isolate = if let Some(run) = st.runs.get_mut(&run_key) {
            let isolate = run.flow_installed || !run.resumed;
            run.flow_installed = true;
            run.isolate_runs = isolate_runs || talk.is_some();
            run.talk = talk;
            isolate
        } else {
            false
        };
        if should_isolate {
            st.isolate_run(run_key);
        }
        drop(st);
        self.hub.changed.notify_all();
    }

    /// The flow run this root's agents work in now (messages between agents
    /// joined by a can-talk wire pulse it in the live view); each run counts
    /// its questions afresh, and custom-flow runs isolate bus state from
    /// previous runs.
    pub fn set_flow_run(&self, flow_run: Option<RunId>) {
        let mut st = self.hub.lock();
        let Some(run_key) = st.seats.get(&self.key).map(|seat| seat.run) else { return };
        let should_isolate = if let Some(run) = st.runs.get_mut(&run_key) {
            let changed = run.flow_run != flow_run;
            run.flow_run = flow_run.clone();
            run.asked.clear();
            changed && flow_run.is_some() && run.isolate_runs
        } else {
            false
        };
        if should_isolate {
            st.isolate_run(run_key);
        }
        drop(st);
        self.hub.changed.notify_all();
    }

    /// Continue a cut-off flow run after `Command::Resume`: binds the new
    /// `FlowRun` id and resets per-run ask counters without isolating the
    /// cut-off run's `#brief`, board tasks, or prior seats.
    pub fn resume_flow_run(&self, flow_run: RunId) {
        let mut st = self.hub.lock();
        let Some(run_key) = st.seats.get(&self.key).map(|seat| seat.run) else { return };
        if let Some(run) = st.runs.get_mut(&run_key) {
            run.flow_run = Some(flow_run);
            run.asked.clear();
        }
    }

    /// How this root's run brings a finished agent back to answer a question
    /// ([`Self::ask`]).
    pub fn set_reviver(&self, reviver: Option<Reviver>) {
        let mut st = self.hub.lock();
        let Some(run) = st.seats.get(&self.key).map(|seat| seat.run) else { return };
        if let Some(run) = st.runs.get_mut(&run) {
            run.reviver = reviver;
        }
    }

    /// Where pings about new mail go (the agent's inbox).
    pub fn connect(&self, notify: Notify) {
        if let Some(seat) = self.hub.lock().seats.get_mut(&self.key) {
            seat.notify = Some(notify);
        }
    }

    /// A worker is done: its result `envelope` goes to its parent (`quiet`
    /// when the parent gets it from a blocking `task` already), then it
    /// leaves. A held one ([`Self::hold`]) does so once its call adopts it.
    pub fn finish(&self, envelope: &str, quiet: bool, end: End) {
        let mut held = self.held();
        if matches!(*held, Held::No) {
            drop(held);
            self.finish_now(envelope, quiet, end);
        } else {
            *held = Held::Finished { envelope: envelope.to_owned(), quiet, end };
        }
    }

    /// A worker started before its `task` call ran: however it ends, it
    /// tells nobody until the call adopts it ([`Self::adopt`]); a call that
    /// never runs discards it ([`Self::discard`]) and its result with it.
    pub fn hold(&self) {
        *self.held() = Held::Working;
    }

    /// Its `task` call ran: a result it finished with meanwhile goes out
    /// now, and from now on it finishes as any worker does.
    pub fn adopt(&self) {
        let held = std::mem::take(&mut *self.held());
        if let Held::Finished { envelope, quiet, end } = held {
            self.finish_now(&envelope, quiet, end);
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn finish_now(&self, envelope: &str, quiet: bool, end: End) {
        let relays = if !self.left.load(Ordering::SeqCst) {
            let mut st = self.hub.lock();
            // Deliver to the nearest live ancestor: its direct parent while
            // running, else an ancestor still live (e.g., the root lead when
            // the user revived a grandchild after its parent had finished).
            let mut cursor = st.seat(self.key).and_then(|seat| seat.parent);
            let mut parent = None;
            while let Some(ancestor) = cursor {
                if st.live(ancestor) {
                    parent = Some(ancestor);
                    break;
                }
                cursor = st.seat(ancestor).and_then(|seat| seat.parent);
            }
            match parent {
                Some(parent) => {
                    match self.post_with(&mut st, Target::Direct(vec![parent]), MessageKind::Result, envelope, None, false, quiet, &[]) {
                        Ok((_, relays)) => relays,
                        Err(error) => {
                            log::warn!("flock: @{}'s result didn't reach its parent: {error}", self.name);
                            Vec::new()
                        }
                    }
                }
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        dispatch_relays(relays);
        self.leave_as(end);
    }

    /// Agents below this one that haven't finished.
    pub fn running_descendants(&self) -> usize {
        let st = self.hub.lock();
        st.seats.iter().filter(|(key, seat)| seat.presence != Presence::Done && st.descends_from(**key, self.key)).count()
    }

    /// Wait until `names` (default: every running worker of this agent)
    /// have finished, or a message other than a result arrives, or
    /// `timeout` passes; then take the unread results and mail. The wait
    /// goes on until [`LINGER`] after the first message came, so that
    /// messages arriving together are read together; a question, a handoff,
    /// a blocker or the last of `names` finishing ends it at once.
    pub fn wait_agents(&self, names: &[String], timeout: Duration, abort: &AbortSignal) -> Result<AgentsWaited, String> {
        let (targets, (start_mail, start_urgent), waiting) = {
            let st = self.hub.lock();
            let (me, run) = st.run_of(self.key)?;
            let children: Vec<u64> = st.members(me.run).into_iter().filter(|key| st.seats[key].parent == Some(self.key)).collect();
            let mut targets = Vec::new();
            for name in names.iter().map(|name| name.trim()).filter(|name| !name.is_empty()) {
                // (The newest: one that was resumed left a finished seat.)
                let found = children.iter().rfind(|key| same_name(&st.seats[*key].name, name));
                targets.push(*found.ok_or(format!("`{name}` isn't one of your workers (`agents` lists them)."))?);
            }
            if names.is_empty() {
                targets = children.into_iter().filter(|key| st.live(*key)).collect();
            }
            let unread = run.store.inbox_after(&run.session, &self.name, true, run.message_floor, 100).map_err(db_error)?;
            // How much longer mail that waits already holds the wait: the
            // rest of its moment, or none of it for an urgent one.
            let now = now_ms();
            let waiting = unread
                .iter()
                .filter(|row| row.kind != MessageKind::Result)
                .map(|row| {
                    let waited = Duration::from_millis((now - row.created_at).max(0) as u64);
                    if is_urgent(row.kind, &row.body) { Duration::ZERO } else { LINGER.saturating_sub(waited) }
                })
                .min();
            (targets, (me.mail, me.urgent), waiting)
        };
        let finished = |st: &State| targets.iter().all(|key| !st.live(*key));
        let key = self.key;
        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        if waiting.is_none() && !finished(&self.hub.lock()) {
            let waited = self.hub.wait_for(key, deadline, abort, |st| {
                let mail = st.seat(key).map_or(start_mail, |seat| seat.mail);
                (finished(st) || mail > start_mail).then_some(())
            });
            match waited {
                Waited::Got(()) => {}
                Waited::TimedOut => timed_out = true,
                Waited::Aborted => return Err("Aborted.".into()),
            }
        }
        // Mail came (or nobody is left to wait for): more gets a moment to arrive.
        if !timed_out {
            let lingered = self.hub.wait_for(key, deadline.min(Instant::now() + waiting.unwrap_or(LINGER)), abort, |st| {
                let urgent = st.seat(key).map_or(start_urgent, |seat| seat.urgent);
                (finished(st) || urgent > start_urgent).then_some(())
            });
            if let Waited::Aborted = lingered {
                return Err("Aborted.".into());
            }
        }
        let mut st = self.hub.lock();
        let (_, run) = st.run_of(self.key)?;
        let rows = run.store.inbox_after(&run.session, &self.name, true, run.message_floor, 100).map_err(db_error)?;
        let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
        run.store.mark(&run.session, &self.name, &ids, Mark::Read, now_ms()).map_err(db_error)?;
        let running = targets.iter().filter(|key| st.live(**key)).map(|key| st.seats[key].name.clone()).collect();
        if let Some(seat) = st.seats.get_mut(&self.key) {
            seat.pending.retain(|id| !ids.contains(id));
        }
        let (results, mail) = rows.into_iter().partition(|row| row.kind == MessageKind::Result);
        Ok(AgentsWaited { results, mail, running, timed_out })
    }

    /// Leave without a result: stopped before finishing.
    pub fn leave(&self) {
        self.leave_as(End::Stopped);
    }

    /// Leave as failed without posting a result envelope: for a worker whose
    /// OS thread could not be started after its seat was registered.
    pub fn fail(&self) {
        self.leave_as(End::Failed);
    }

    /// Leave without a trace, for a worker that should never have run (its
    /// `task` call didn't): it tells nobody, and its seat, saved row,
    /// transcript and messages go.
    pub fn discard(&self) {
        self.left.store(true, Ordering::SeqCst);
        let mut guard = self.hub.lock();
        let st = &mut *guard;
        let Some(seat) = st.seats.remove(&self.key) else { return };
        let Some(run) = st.runs.get_mut(&seat.run) else { return };
        for members in run.channels.values_mut() {
            members.remove(&self.key);
        }
        match run.store.forget_agent(&run.session, &seat.name, now_ms()) {
            Ok((sent, released)) => {
                if released {
                    emit_board(run);
                }
                for other in st.seats.values_mut().filter(|other| other.run == seat.run) {
                    other.pending.retain(|id| !sent.contains(id));
                }
            }
            Err(error) => log::warn!("flock: can't forget @{}: {error:#}", seat.name),
        }
        st.version += 1;
        st.roster += 1;
        drop(guard);
        self.hub.changed.notify_all();
        self.hub.roster_changed.notify_all();
    }

    /// Its run's store, session id, and UI emitter, snapshotted so SQLite
    /// queries run after releasing the hub lock.
    fn with_run<T>(&self, f: impl FnOnce(&Store, &str, &Emit) -> anyhow::Result<T>) -> Result<T, String> {
        let (store, session, emit) = {
            let st = self.hub.lock();
            let (_, run) = st.run_of(self.key)?;
            (run.store.clone(), run.session.clone(), run.emit.clone())
        };
        f(&store, &session, &emit).map_err(db_error)
    }

    /// This agent started (or was revived) on `task` as `agent`.
    pub fn record_start(&self, agent: &str, role: Option<&str>, task: &str) {
        self.record_start_under(agent, role, task, None);
    }

    /// Like [`Self::record_start`], preserving `parent_override` when given
    /// (for a revived grandchild whose original parent has no bus seat in a
    /// reopened session).
    pub fn record_start_under(&self, agent: &str, role: Option<&str>, task: &str, parent_override: Option<&str>) {
        let recorded = (|| {
            let (store, session, parent, node) = {
                let st = self.hub.lock();
                let (_, run) = st.run_of(self.key)?;
                let seat = st.seat(self.key);
                // The lead's own agents have no parent to name.
                let seat_parent = seat
                    .and_then(|seat| seat.parent)
                    .and_then(|parent| st.seat(parent))
                    .filter(|parent| parent.parent.is_some())
                    .map(|parent| parent.name.clone());
                let parent = parent_override.map(Arc::from).or(seat_parent);
                let node = seat.and_then(|seat| seat.node.clone());
                (run.store.clone(), run.session.clone(), parent, node)
            };
            store.agent_started(&session, &self.name, agent, role, task, parent.as_deref(), node.as_deref(), now_ms()).map_err(db_error)
        })();
        if let Err(error) = recorded {
            log::warn!("flock: can't record @{}: {error}", self.name);
        }
        self.hub.touch();
    }

    /// Every live agent below this one is told to stop on purpose (the
    /// user's Stop, this agent's own end): each is `stopped` from now on,
    /// where an agent cut off with the session ends `interrupted`. Saved at
    /// once: the session may be gone before they get to leave.
    pub fn stop_descendants(&self) {
        let mut st = self.hub.lock();
        let below: Vec<u64> = st.seats.keys().copied().filter(|key| st.live(*key) && st.descends_from(*key, self.key)).collect();
        for key in below {
            st.tell_to_stop(key);
        }
    }

    /// This agent was told to stop on purpose (the user stopped its turn).
    pub fn stopping(&self) {
        self.hub.lock().tell_to_stop(self.key);
    }

    /// Whether it was told to stop on purpose ([`Self::stop_descendants`],
    /// [`Self::stopping`]); else what ends it is the session's end. Known
    /// after its seat is gone too (the session left first).
    pub fn told_to_stop(&self) -> bool {
        self.told.load(Ordering::SeqCst)
    }

    /// `Command::Resume` takes up what dove's closing cut off: the run's
    /// `interrupted` agents, oldest change first. They are `stopped` from
    /// here on (each is `running` again once it starts), and the briefing
    /// that listed them for the lead to revive is dropped.
    pub fn take_interrupted(&self) -> Vec<SavedAgent> {
        let cut = self.saved_agents().into_iter().filter(|agent| agent.status == "interrupted").collect();
        if let Err(error) = self.with_run(|store, session, _| store.settle_interrupted(session, now_ms())) {
            log::warn!("flock: can't settle the interrupted agents: {error}");
        }
        let mut st = self.hub.lock();
        if let Some(run) = st.seats.get(&self.key).map(|seat| seat.run)
            && let Some(run) = st.runs.get_mut(&run)
        {
            run.recovered = None;
        }
        cut
    }

    /// The run's `interrupted` agents are `stopped`, and the tasks they
    /// held stay open for anyone: the user went on without them, so a
    /// later restart doesn't offer them again.
    pub fn settle_interrupted(&self) {
        let settled = self.with_run(|store, session, _| {
            store.settle_interrupted(session, now_ms())?;
            store.forget_cuts(session)
        });
        if let Err(error) = settled {
            log::warn!("flock: can't settle the interrupted agents: {error}");
        }
    }

    /// This agent goes on after dove's closing cut it off: the tasks it
    /// held then (open again since) are its own again.
    pub fn reclaim(&self) {
        let task_floor = self.hub.lock().run_of(self.key).map_or(0, |(_, run)| run.task_floor);
        let reclaimed = self.with_run(|store, session, emit| {
            let cut = store.tasks_cut_from(session, &self.name)?;
            for number in &cut {
                let note = format!("@{} went on with it when dove reopened", self.name);
                store.set_task(session, *number, TaskState::Claimed, Some(&self.name), Some(&note), now_ms())?;
            }
            if !cut.is_empty() {
                match store.tasks_after(session, task_floor) {
                    Ok(tasks) => (emit)(Event::TaskBoard { tasks }),
                    Err(error) => log::warn!("flock: can't read the board: {error:#}"),
                }
            }
            Ok(())
        });
        if let Err(error) = reclaimed {
            log::warn!("flock: can't give @{} its tasks back: {error}", self.name);
        }
    }

    /// How it was started, kept so that a revival starts it the same way.
    pub fn record_spec(&self, spec: &str) {
        if let Err(error) = self.with_run(|store, session, _| store.agent_prompt_part(session, &self.name, "spec", spec)) {
            log::warn!("flock: can't save how @{} was started: {error}", self.name);
        }
    }

    /// The preamble it runs with, kept so that a revival runs with the same.
    pub fn record_preamble(&self, preamble: &str) {
        if let Err(error) = self.with_run(|store, session, _| store.agent_prompt_part(session, &self.name, "preamble", preamble)) {
            log::warn!("flock: can't save @{}'s preamble: {error}", self.name);
        }
    }

    /// Its latest tool call, and the files it changed.
    pub fn record_activity(&self, activity: &str, files: &[String]) {
        if let Err(error) = self.with_run(|store, session, _| store.agent_activity(session, &self.name, activity, files, now_ms())) {
            log::warn!("flock: can't record @{}'s activity: {error}", self.name);
        }
        self.hub.touch();
    }

    /// The folder this root's session works in: tasks in the same project
    /// hear of each other, and Live Share bridges scope to matching repos.
    pub fn set_place(&self, cwd: &Path) {
        let place = Place::of(cwd);
        let changed = {
            let mut st = self.hub.lock();
            let run = st.seats.get(&self.key).map(|seat| seat.run);
            if let Some(run) = run.and_then(|run| st.runs.get_mut(&run)) {
                let changed = run.work.place.as_ref() != Some(&place);
                run.work.place = Some(place);
                if changed {
                    st.roster += 1;
                }
                changed
            } else {
                false
            }
        };
        if changed {
            self.hub.roster_changed.notify_all();
        }
        self.publish();
    }

    /// The user asked `prompt` of this root.
    pub fn working_on(&self, prompt: &str) {
        self.with_work(|work| work.asked(prompt));
        self.publish();
    }

    /// Other dove processes read what its run is at work on now.
    fn publish(&self) {
        let mut st = self.hub.lock();
        if let Some(run) = st.seats.get(&self.key).map(|seat| seat.run) {
            st.publish(run);
        }
    }

    /// This root's latest tool call (a worker's is [`Self::record_activity`]).
    pub fn now(&self, activity: &str) {
        self.with_work(|work| {
            if work.now == activity {
                return false;
            }
            activity.clone_into(&mut work.now);
            true
        });
    }

    fn with_work(&self, change: impl FnOnce(&mut Work) -> bool) {
        let changed = {
            let mut st = self.hub.lock();
            let run = st.seats.get(&self.key).map(|seat| seat.run);
            if let Some(run) = run.and_then(|run| st.runs.get_mut(&run)) {
                let changed = change(&mut run.work);
                if changed {
                    st.roster += 1;
                }
                changed
            } else {
                false
            }
        };
        if changed {
            self.hub.roster_changed.notify_all();
        }
    }

    /// It changed `files` in the project itself (not in a copy of its own).
    /// Where another task at work changed one of them too, both hear of it,
    /// once a file: this agent, and the other task's lead. Where another
    /// agent of its own team changed one last, that agent does. A task of
    /// another dove process hears of it when it changes that file again.
    pub fn changed(&self, files: &[PathBuf]) {
        let mut files: Vec<PathBuf> = files.iter().map(|file| canonical_key(file)).collect();
        files.sort_unstable();
        files.dedup();
        let mut st = self.hub.lock();
        let Some((run, is_root)) = st.seats.get(&self.key).map(|seat| (seat.run, seat.parent.is_none())) else { return };
        let Some(mine) = st.runs.get_mut(&run) else { return };
        let (before, modified) = mine.work.record(&self.name, &files);
        let root_files_changed = (is_root && modified)
            || before
                .iter()
                .any(|(_, prev)| st.members(run).into_iter().any(|key| st.seats[&key].parent.is_none() && st.seats[&key].name == *prev));
        for key in st.members(run) {
            // An agent that handed the work on expects the change.
            if !st.live(key) || st.descends_from(self.key, key) || !st.may_talk(key, self.key) {
                continue;
            }
            let theirs = before.iter().filter(|(_, last)| *last == st.seats[&key].name).map(|(file, _)| st.runs[&run].work.shown(file));
            let theirs: Vec<String> = theirs.collect();
            if !theirs.is_empty() {
                let note = format!("@{} changed {} after you did: read it again before you edit it.", self.name, few(&theirs));
                if let Some(seat) = st.seats.get_mut(&key).filter(|seat| !seat.overlaps.contains(&note)) {
                    seat.overlaps.push(note);
                }
            }
        }
        for other in st.neighbors(run) {
            if !st.at_work(other) {
                continue;
            }
            let shared = st.runs[&other].work.shared_with(&files, run);
            if shared.is_empty() {
                continue;
            }
            for (told, reader, about) in [(run, self.key, other), (other, other, run)] {
                if st.seats.get(&reader).is_some_and(|seat| st.is_conductor_root(seat)) {
                    continue;
                }
                let note = overlap_note(&st, told, about, &shared);
                if let Some(run) = st.runs.get_mut(&told) {
                    run.work.note(&shared, about);
                }
                if let (Some(note), Some(seat)) = (note, st.seats.get_mut(&reader)) {
                    seat.overlaps.push(note);
                }
            }
        }
        for other in st.distant(run) {
            let Some(mine) = st.runs.get_mut(&run).map(|run| &mut run.work) else { continue };
            let shared: Vec<String> = mine.meet(&files, &other).iter().map(|file| mine.shown(file)).collect();
            if let Some(seat) = st.seats.get_mut(&self.key).filter(|_| !shared.is_empty()) {
                seat.overlaps.push(format!(
                    "A task in another dove or the `flock` command{} and yours both changed {}. Read the current text before \
                     editing there again and keep what that task wrote. You can't message it: tell the user if the changes \
                     don't fit together.",
                    asked_of(&other.work.ask),
                    few(&shared)
                ));
            }
        }
        if root_files_changed {
            st.roster += 1;
        }
        st.publish(run);
        drop(st);
        if root_files_changed {
            self.hub.roster_changed.notify_all();
        }
    }

    /// Send what `review` (a result with `issues`, each with its `path`,
    /// `severity`, `problem` and `fix`) found to the agents that made those
    /// changes: at work, as a message; finished, for when they are resumed.
    /// Minor ones and this agent's own parent's, which reads the review, are
    /// left out. Returns who has what, for that parent. In a user's flow,
    /// whose wires say who reads a review, nothing.
    pub fn share_findings(&self, review: &serde_json::Value) -> Option<String> {
        let mut st = self.hub.lock();
        let (me, run) = st.run_of(self.key).ok()?;
        if run.talk.is_some() {
            return None;
        }
        let (parent, run_key) = (me.parent, me.run);
        let mut found: BTreeMap<Arc<str>, Vec<String>> = BTreeMap::new();
        for issue in review.get("issues")?.as_array()? {
            let text = |key: &str| issue.get(key).and_then(serde_json::Value::as_str).map(str::trim).filter(|text| !text.is_empty());
            let (Some(path), Some(problem)) = (text("path"), text("problem")) else { continue };
            let severity = text("severity").unwrap_or("major");
            let Some(author) = run.work.author(path).filter(|_| severity != "minor") else { continue };
            let fix = text("fix").map(|fix| format!(" Fix: {fix}")).unwrap_or_default();
            found.entry(author.clone()).or_default().push(format!("- {path} ({severity}): {problem}{fix}"));
        }
        let (mut sent, mut kept, mut relays) = (Vec::new(), Vec::new(), Vec::new());
        for (author, findings) in found {
            let seats: Vec<u64> = st.members(run_key).into_iter().filter(|key| st.seats[key].name == author).collect();
            let named = format!("@{author} ({})", findings.len());
            match seats.iter().copied().find(|key| st.live(*key)) {
                Some(key) if Some(key) == parent || key == self.key => {}
                Some(key) => {
                    let body = format!(
                        "My review of what you changed found this. Fix what holds before you hand in; your lead has the verdict.\n{}",
                        findings.join("\n")
                    );
                    match self.post(&mut st, Target::Direct(vec![key]), MessageKind::Message, &body, None, false) {
                        Ok((_, more)) => {
                            sent.push(named);
                            relays.extend(more);
                        }
                        Err(error) => log::warn!("flock: @{author} didn't get the findings of @{}: {error}", self.name),
                    }
                }
                None if seats.is_empty() => {}
                None => {
                    let run = st.runs.get(&run_key)?;
                    match run.store.keep_findings(&run.session, &author, &findings.join("\n")) {
                        Ok(()) => kept.push(named),
                        Err(error) => log::warn!("flock: can't keep the findings for @{author}: {error:#}"),
                    }
                }
            }
        }
        drop(st);
        dispatch_relays(relays);
        let mut notes = Vec::new();
        if !sent.is_empty() {
            notes.push(format!("Sent to who made the change and is still at work: {}.", sent.join(", ")));
        }
        if !kept.is_empty() {
            notes.push(format!(
                "Made by agents that have finished: {}. `task` with `resume: <name>` brings one back with its findings in its prompt, \
                 so don't repeat them.",
                kept.join(", ")
            ));
        }
        (!notes.is_empty()).then(|| notes.join("\n"))
    }

    /// What reviews found in this agent's changes after it finished, once.
    pub fn take_findings(&self) -> Option<String> {
        let findings = self.with_run(|store, session, _| store.take_findings(session, &self.name)).unwrap_or_else(|error| {
            log::warn!("flock: can't read the findings for @{}: {error}", self.name);
            None
        });
        Some(format!("A review of what you changed found:\n{}", findings?))
    }

    /// What [`Self::changed`] left for this agent to read, once.
    pub fn take_overlaps(&self) -> Option<String> {
        let notes = std::mem::take(&mut self.hub.lock().seats.get_mut(&self.key)?.overlaps);
        (!notes.is_empty()).then(|| format!("<flock-briefing>\n{}\n</flock-briefing>", notes.join("\n")))
    }

    /// The peers that joined or finished since this agent last heard of them.
    pub fn take_peers(&self) -> Option<String> {
        let mut st = self.hub.lock();
        let known = st.seats.get(&self.key)?.peers.as_ref()?;
        let live = st.peers(self.key);
        let now: BTreeSet<Arc<str>> = live.iter().map(|key| st.seats[key].name.clone()).collect();
        if now == *known {
            return None;
        }
        let (_, run) = st.run_of(self.key).ok()?;
        let saved = run.store.saved_agents(&run.session).unwrap_or_default();
        let saved = |name: &str| saved.iter().find(|agent| same_name(&agent.name, name));
        let joined = now.difference(known).map(|name| match saved(name) {
            Some(agent) => format!("@{name} (\"{}\")", clip(agent.task.trim(), 80)),
            None => format!("@{name}"),
        });
        let finished = known.difference(&now).map(|name| match saved(name) {
            Some(agent) if !matches!(&*agent.status, "done" | "running") => format!("@{name} ({})", agent.status),
            Some(agent) if !agent.files.is_empty() => format!("@{name} (changed {})", few(&agent.files)),
            _ => format!("@{name}"),
        });
        let list = |what: &str, names: Vec<String>| {
            if names.is_empty() { String::new() } else { format!("{what}: {}.\n", few(&names)) }
        };
        let text = list("Joined", joined.collect()) + &list("Finished", finished.collect());
        st.seats.get_mut(&self.key)?.peers = Some(now);
        Some(format!("<flock-briefing>\n{text}</flock-briefing>"))
    }

    /// What the team's brief says that this agent hasn't read: all of it,
    /// what the user asked of the team and what is open on the board, when
    /// it has just started. In a user's flow, whose wires say who tells whom
    /// what, only what those who may message it wrote and left open.
    pub fn take_brief(&self) -> Option<String> {
        let mut st = self.hub.lock();
        let (seat, run) = st.run_of(self.key).ok()?;
        let wired = run.talk.is_some();
        let (facts, read) = run.contracts.brief_since(seat.last_contract_seq, &self.name, |name| st.may_hear(self.key, name));
        let starts = !seat.briefed;
        let mut text = String::new();
        if starts && !wired && seat.parent.is_some() && !run.work.ask.is_empty() {
            text.push_str(&format!(
                "For orientation, the user asked of the whole team: \"{}\" Your assignment says which part is yours.\n",
                clip(&run.work.ask, ASK_CHARS)
            ));
        }
        if !facts.is_empty() {
            text.push_str(if starts { "The team's brief, settled for everyone:\n" } else { "New in the team's brief:\n" });
            text.push_str(&facts);
        }
        if starts && seat.parent.is_some() {
            let board = run.store.open_tasks_after(&run.session, run.task_floor).unwrap_or_default();
            let open: Vec<String> =
                board.iter().filter(|(task, by)| st.task_visible(self.key, task, by)).map(|(task, _)| item(task)).collect();
            if !open.is_empty() {
                let more = open.len().saturating_sub(BRIEF_ITEMS);
                let more = if more > 0 { format!(" (+{more} more: `tasks`)") } else { String::new() };
                text.push_str(&format!(
                    "Open on the board, nobody on them yet: {}{more}. If your assignment covers one, `task_claim` it, then \
                     `task_done`; leave the others.\n",
                    open[..open.len().min(BRIEF_ITEMS)].join("; ")
                ));
            }
        }
        let seat = st.seats.get_mut(&self.key)?;
        seat.last_contract_seq = read;
        seat.briefed = true;
        (!text.is_empty()).then(|| format!("<flock-briefing>\n{text}</flock-briefing>"))
    }

    /// This agent is revived: its transcript has the user's request already.
    pub fn goes_on(&self) {
        if let Some(seat) = self.hub.lock().seats.get_mut(&self.key) {
            seat.briefed = true;
        }
    }

    /// Record `body` in the team's brief: agents at work read it at their
    /// next step, later ones as they start. Nobody is woken for it.
    fn record(&self, st: &mut State, body: &str) -> Result<Sent, String> {
        use super::mailbox_policy::{MAX_PAYLOAD_CHARS, MailIntent, brief_topic};
        let length = body.trim().chars().count();
        if length > MAX_PAYLOAD_CHARS {
            return Err(format!(
                "An entry of the brief is at most {MAX_PAYLOAD_CHARS} characters (this one has {length}): every agent reads it. \
                 Keep the fact, and name the file that has the rest."
            ));
        }
        let (me, run) = st.run_of(self.key)?;
        let (key, at) = (me.run, now_ms());
        let message = NewMessage {
            session: &run.session,
            conversation: BRIEF,
            from: &self.name,
            to: BRIEF,
            kind: MessageKind::Message,
            body,
            reply_to: None,
            requires_ack: false,
            at,
        };
        let id = run.store.insert(&message, &[]).map_err(db_error)?;
        (run.emit)(Event::AgentMessage {
            id: id.to_string().into(),
            from: self.name.clone(),
            to: BRIEF.into(),
            body: body.to_owned(),
            at,
            kind: MessageKind::Message,
            reply_to: None,
        });
        if let Some(run) = st.runs.get_mut(&key) {
            run.contracts.post(&*self.name, MailIntent::Contract, brief_topic(body), body)?;
        }
        Ok(Sent { id, channel: Some(BRIEF.into()), receipts: Vec::new() })
    }

    /// For a root at the start of its turn: the other tasks at work in its
    /// project. `None` when it was told of the same ones before.
    #[cfg(test)]
    pub fn meet_neighbors(&self) -> Option<String> {
        self.meet_neighbors_except(None)
    }

    /// Like [`Self::meet_neighbors`], skipping `skip_session` (a side thread's
    /// own root main task, which it tracks directly via its live sync).
    pub fn meet_neighbors_except(&self, skip_session: Option<&str>) -> Option<String> {
        let mut st = self.hub.lock();
        let run = st.seats.get(&self.key).filter(|seat| seat.parent.is_none())?.run;
        let others: Vec<u64> = st
            .neighbors(run)
            .into_iter()
            .filter(|other| {
                st.at_work(*other) && skip_session.is_none_or(|skip| st.runs.get(other).is_none_or(|other_run| other_run.session != skip))
            })
            .collect();
        let mut distant = st.distant(run);
        if let Some(skip) = skip_session {
            distant.retain(|task| task.session != skip);
        }
        let mut met: Vec<(Arc<str>, String)> =
            others.iter().filter_map(|other| Some((st.seats.get(other)?.name.clone(), st.runs.get(other)?.work.ask.clone()))).collect();
        met.extend(distant.iter().map(|task| (task.session.as_str().into(), task.work.ask.clone())));
        let work = &mut st.runs.get_mut(&run)?.work;
        if work.introduced == met {
            return None;
        }
        work.introduced = met;
        let lines: String = others.iter().take(NEIGHBORS_SHOWN).filter_map(|other| st.neighbor_line(run, *other)).collect();
        let mut text = st.distant_lines(run, &distant);
        if !lines.is_empty() {
            text = format!(
                "Other tasks are at work in this project now:\n{lines}Don't redo their work or undo their changes: before yours \
                 would touch the same files, `message` them by name. `agents` shows what they are doing.\n{text}"
            );
        }
        (!text.is_empty()).then(|| format!("<flock-briefing>\n{text}</flock-briefing>"))
    }

    /// The name of the lead whose chat is `session` (a side thread's main
    /// task), while it is open here and answerable.
    pub fn lead_of(&self, session: &str) -> Option<Arc<str>> {
        let st = self.hub.lock();
        let (key, _) = st.runs.iter().find(|(_, run)| !run.team && !run.conductor && run.session == session)?;
        st.seat(*key).filter(|_| st.live(*key)).map(|seat| seat.name.clone())
    }

    /// Mark whether this root run is an unpromoted `/btw` side thread.
    /// While true, it is excluded from Live Share teammate rosters, incoming
    /// Live Share fallback routing, Live Share notices, neighbor briefings,
    /// and cross-process postings until promoted.
    pub fn set_side_thread(&self, side: bool) {
        let mut st = self.hub.lock();
        let Some(run_key) = st.seats.get(&self.key).map(|seat| seat.run) else { return };
        if let Some(seat) = st.seats.get_mut(&self.key) {
            seat.wake = !side;
        }
        let changed = st.runs.get_mut(&run_key).is_some_and(|run| {
            let changed = run.side_thread != side;
            run.side_thread = side;
            if side {
                run.notice = None;
            }
            changed
        });
        if changed {
            st.roster += 1;
            drop(st);
            self.hub.roster_changed.notify_all();
        }
    }

    /// Snapshot of a live run's current status, activity, changed files, and
    /// subagents for `session` (used to keep a `/btw` side thread synced with
    /// its parent main task).
    pub fn live_summary_of(&self, session: &str) -> Option<ParentLiveSnapshot> {
        let st = self.hub.lock();
        let (&key, run) = st.runs.iter().find(|(_, run)| !run.team && run.session == session)?;
        let lead = st.seat(key).filter(|_| st.live(key))?;
        let mut workers = Vec::new();
        for member_key in st.members(key) {
            if member_key == key {
                continue;
            }
            let Some(seat) = st.seat(member_key) else { continue };
            if seat.earlier || seat.proxy.is_some() {
                continue;
            }
            workers.push(ParentWorkerSnapshot {
                name: seat.name.clone(),
                role: seat.role.clone(),
                status: status_name(seat),
                live: seat.presence != Presence::Done,
                files: run.work.files_of(&seat.name),
            });
        }
        Some(ParentLiveSnapshot {
            lead_name: lead.name.clone(),
            status: status_name(lead),
            ask: run.work.ask.clone(),
            now: run.work.now.clone(),
            files: run.work.files(),
            workers,
        })
    }

    /// One entry of its transcript, kept so it can be revived.
    pub fn save_entry(&self, entry: &Entry) {
        let json = serde_json::json!({
            "id": &*entry.id,
            "parentId": entry.parent_id.as_deref(),
            "seq": entry.seq,
            "createdAt": entry.created_at,
            "body": entry.body,
        });
        if let Err(error) = self.with_run(|store, session, _| store.save_entry(session, &self.name, entry.seq, &json.to_string())) {
            log::warn!("flock: can't save @{}'s transcript: {error}", self.name);
        }
    }

    /// What one of its replies that is no entry of its transcript cost (a
    /// retried attempt, a reply a guard dropped), kept for its lead's task
    /// where Settings › Spending reads it.
    pub fn record_aside(&self, message: &dove_llm::AssistantMessage) {
        let kept = self.with_run(|store, session, _| match store {
            Store::Sessions(sessions) => sessions.record_aside(Some(session), "aside", message),
            Store::Memory(_) => Ok(()),
        });
        if let Err(error) = kept {
            log::warn!("flock: can't keep what @{}'s reply cost: {error}", self.name);
        }
    }

    /// The names this run's agents have used (live or not).
    pub fn saved_names(&self) -> Vec<String> {
        self.with_run(|store, session, _| store.saved_agents(session)).unwrap_or_default().into_iter().map(|agent| agent.name).collect()
    }

    /// Names of all currently live seats (including the root lead) in this run.
    pub fn live_names(&self) -> Vec<String> {
        let st = self.hub.lock();
        let Some(run) = st.seats.get(&self.key).map(|seat| seat.run) else { return Vec::new() };
        st.seats.values().filter(|seat| seat.run == run && seat.presence != Presence::Done).map(|seat| seat.name.to_string()).collect()
    }

    /// Every agent this run kept, oldest change first (empty outside a
    /// saved run): a resumed session lists them again.
    pub(crate) fn saved_agents(&self) -> Vec<SavedAgent> {
        self.with_run(|store, session, _| store.saved_agents(session)).unwrap_or_default()
    }

    /// What agent `name` of this run spent and how long it ran, from its
    /// saved transcript ([`spent_of`]).
    pub(crate) fn spent(&self, name: &str) -> (dove_agent_model::Usage, Option<u64>) {
        let rows = self.with_run(|store, session, _| store.entries(session, name)).unwrap_or_default();
        spent_of(&parse_entries(&rows))
    }

    /// An agent of this run that isn't running (it finished or was stopped)
    /// and its transcript, to revive it.
    pub fn saved(&self, name: &str) -> Result<(SavedAgent, Vec<Entry>), String> {
        let (store, session, live_names) = {
            let st = self.hub.lock();
            let (me, run) = st.run_of(self.key)?;
            let live_names: Vec<Arc<str>> = st
                .seats
                .values()
                .filter(|seat| seat.run == me.run && seat.presence != Presence::Done)
                .map(|seat| seat.name.clone())
                .collect();
            (run.store.clone(), run.session.clone(), live_names)
        };
        let agents = store.saved_agents(&session).map_err(db_error)?;
        let Some(agent) = agents.into_iter().find(|agent| same_name(&agent.name, name)) else {
            return Err(format!("No agent `{name}` ran in this session, so there is nothing to resume."));
        };
        if agent.status == "running" || live_names.iter().any(|live| same_name(live, &agent.name)) {
            return Err(format!("@{} is still running; message it instead.", agent.name));
        }
        let rows = store.entries(&session, &agent.name).map_err(db_error)?;
        let mut entries = parse_entries(&rows);
        close_open_calls(&mut entries);
        Ok((agent, entries))
    }

    fn leave_as(&self, end: End) {
        if !self.left.swap(true, Ordering::SeqCst) {
            self.hub.leave(self.key, end);
        }
    }

    pub fn set_presence(&self, presence: Presence, model: Option<&str>) {
        let mut st = self.hub.lock();
        let Some(seat) = st.seats.get_mut(&self.key) else { return };
        if seat.presence == Presence::Done {
            return;
        }
        let (run, changed) = (seat.run, seat.presence != presence);
        seat.presence = presence;
        if let Some(model) = model
            && *seat.model != *model
        {
            seat.model = model.into();
        }
        if changed {
            st.roster += 1;
            st.publish(run);
            drop(st);
            self.hub.changed.notify_all();
            self.hub.roster_changed.notify_all();
        }
    }

    /// Whether messages may wake this agent when it is idle.
    pub fn set_wake(&self, wake: bool) {
        if let Some(seat) = self.hub.lock().seats.get_mut(&self.key) {
            seat.wake = wake;
        }
    }

    pub fn wakes(&self) -> bool {
        self.hub.lock().seat(self.key).is_some_and(|seat| seat.wake)
    }

    /// The root's session now exists: rows written under the provisional id
    /// move to it.
    pub fn set_session(&self, session: &str) {
        let mut st = self.hub.lock();
        let Some(key) = st.seats.get(&self.key).map(|seat| seat.run) else { return };
        let Some(run) = st.runs.get_mut(&key) else { return };
        if run.session == session {
            return;
        }
        if let Err(error) = run.store.rename_session(&run.session, session) {
            log::warn!("flock: can't move the run to session {session}: {error:#}");
        }
        run.session = session.to_owned();
        run.posts = true;
        st.publish(key);
    }

    /// Mail is waiting for this agent's next step.
    pub fn has_pending(&self) -> bool {
        self.hub.lock().seat(self.key).is_some_and(|seat| !seat.pending.is_empty())
    }

    /// This run's messages (any sender or recipient) whose text or
    /// participants contain `query`, newest first. In a wired flow, limited to
    /// messages this agent sent or received and `#brief` entries from speakers
    /// it may hear.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Stored>, String> {
        if query.trim().len() < 2 {
            return Err("Search for at least two characters.".into());
        }
        let (store, session, message_floor, hearable) = {
            let st = self.hub.lock();
            let (_, run) = st.run_of(self.key)?;
            let hearable = st.hearable_names(self.key)?;
            (run.store.clone(), run.session.clone(), run.message_floor, hearable)
        };
        let Some(hearable) = hearable else {
            return store.search_after(Some(&session), query.trim(), message_floor, limit).map_err(db_error);
        };
        let rows = store.search_after(Some(&session), query.trim(), message_floor, i32::MAX as usize).map_err(db_error)?;
        let mut visible = Vec::new();
        for row in rows {
            let allowed = same_name(&self.name, &row.from)
                || (row.conversation == BRIEF && hearable.contains(&norm_name(&row.from)))
                || store.is_recipient(&session, &self.name, row.id).map_err(db_error)?;
            if allowed {
                visible.push(row);
                if visible.len() >= limit {
                    break;
                }
            }
        }
        Ok(visible)
    }

    /// The digest of new messages for the agent's next step (≤
    /// [`BRIEFING_CHARS`]); what it shows is marked delivered. `None` when
    /// nothing is new.
    pub fn briefing(&self) -> Option<String> {
        match (self.take_notice(), self.mail_briefing()) {
            (Some(notice), Some(mail)) => Some(format!("{notice}\n{mail}")),
            (notice, mail) => notice.or(mail),
        }
    }

    /// What a resumed run found interrupted, then Live Share's notices;
    /// the lead's, once.
    fn take_notice(&self) -> Option<String> {
        let mut st = self.hub.lock();
        let run = st.seats.get(&self.key).filter(|seat| seat.parent.is_none())?.run;
        let run = st.runs.get_mut(&run)?;
        match (run.recovered.take(), run.notice.take()) {
            (Some(recovered), Some(notice)) => Some(format!("{recovered}\n{notice}")),
            (recovered, notice) => recovered.or(notice),
        }
    }

    fn mail_briefing(&self) -> Option<String> {
        let mut st = self.hub.lock();
        let seat = st.seats.get_mut(&self.key)?;
        if seat.pending.is_empty() || seat.presence == Presence::Done {
            return None;
        }
        let ids: Vec<i64> = seat.pending.drain(..).collect();
        let run = st.runs.get(&st.seats[&self.key].run)?;
        let rows = match run.store.received(&run.session, &self.name, &ids) {
            Ok(rows) => rows,
            Err(error) => {
                log::warn!("flock: can't read @{}'s messages: {error:#}", self.name);
                return None;
            }
        };
        let mut rows: Vec<Stored> = rows.into_iter().filter(|row| row.read_at.is_none()).collect();
        if rows.is_empty() {
            return None;
        }
        // What blocks someone, asks for an answer or ends a worker comes first.
        rows.sort_by_key(|row| {
            let urgent = row.kind == MessageKind::Result || is_urgent(row.kind, &row.body);
            (!(urgent || row.requires_ack), row.id)
        });
        let mut text = format!(
            "<flock-briefing>\nNew messages for @{}. Reply with `message` (`to`, or `reply_to` to keep a thread); `inbox` \
             has any clipped messages in full.\n",
            self.name
        );
        let mut shown = Vec::new();
        let mut fully_inlined = Vec::new();
        let inline_results = rows.iter().filter(|r| r.kind == MessageKind::Result).count() <= 2;
        for row in &rows {
            let (line, full) = briefing_line_ex(row, inline_results);
            if text.len() + line.len() > BRIEFING_CHARS && !shown.is_empty() {
                break;
            }
            text.push_str(&line);
            shown.push(row.id);
            if full {
                fully_inlined.push(row.id);
            }
        }
        let more = rows.len() - shown.len();
        if more > 0 {
            text.push_str(&format!("+{more} more unread: call `inbox`.\n"));
        }
        let last_seq = st.seats.get(&self.key).map_or(0, |s| s.last_contract_seq);
        let (contract_digest, included_seq) = run.contracts.render_digest_for(last_seq, &self.name, |from| st.may_hear(self.key, from));
        let mut advanced_contract_seq = None;
        let has_contract_entries = contract_digest.lines().count() > 1;
        if included_seq > last_seq {
            if !has_contract_entries {
                advanced_contract_seq = Some(included_seq);
            } else if text.len() + contract_digest.len() <= BRIEFING_CHARS + 1_600 {
                text.push_str(&contract_digest);
                advanced_contract_seq = Some(included_seq);
            }
        }
        text.push_str("</flock-briefing>");
        if let Err(error) = run.store.mark(&run.session, &self.name, &shown, Mark::Delivered, now_ms()) {
            log::warn!("flock: can't mark messages delivered: {error:#}");
        }
        if !fully_inlined.is_empty()
            && let Err(error) = run.store.mark(&run.session, &self.name, &fully_inlined, Mark::Read, now_ms())
        {
            log::warn!("flock: can't mark inlined messages read: {error:#}");
        }
        if let Some(seq) = advanced_contract_seq
            && let Some(seat) = st.seats.get_mut(&self.key)
        {
            seat.last_contract_seq = seq;
        }
        Some(text)
    }

    /// Post `body`: to an address, or into the thread of `reply_to` when
    /// `to` is empty.
    pub fn send(
        &self,
        to: Option<&str>,
        body: &str,
        reply_to: Option<i64>,
        requires_ack: bool,
        members: &[String],
    ) -> Result<Sent, String> {
        self.send_filtered(to, body, reply_to, requires_ack, members, true)
    }

    /// [`Self::send`] by the user, writing as the lead: the flow's talk
    /// rules don't apply to them.
    pub fn send_as_user(&self, to: &str, body: &str) -> Result<Sent, String> {
        self.send_filtered(Some(to), body, None, false, &[], false)
    }

    fn send_filtered(
        &self,
        to: Option<&str>,
        body: &str,
        reply_to: Option<i64>,
        requires_ack: bool,
        members: &[String],
        filtered: bool,
    ) -> Result<Sent, String> {
        if body.trim().is_empty() {
            return Err("The message is empty.".into());
        }
        if filtered && super::mailbox_policy::zero_ack_enabled() && super::mailbox_policy::is_low_signal_ack(body) {
            crate::flow::trace::emit_mail_suppressed(&self.name, to.unwrap_or("thread"), "zero_ack", body.len());
            return Ok(Sent { id: 0, channel: None, receipts: Vec::new() });
        }
        let (sent, relays, contract_meta) = {
            let mut st = self.hub.lock();
            if to.is_some_and(|to| to.trim().eq_ignore_ascii_case(BRIEF)) {
                return self.record(&mut st, body);
            }
            let target = match (to.map(str::trim).filter(|to| !to.is_empty()), reply_to) {
                (Some(to), _) => st.resolve(self.key, to, members, filtered)?,
                (None, Some(parent)) => self.thread_target(&mut st, parent, filtered)?,
                (None, None) => return Err("Say who it is for (`to`), or which message it answers (`reply_to`).".into()),
            };
            if let Some(parent) = reply_to {
                let (_, run) = st.run_of(self.key)?;
                let found =
                    run.store.message(parent).map_err(db_error)?.filter(|msg| msg.session != run.session || msg.id > run.message_floor);
                if found.is_none() {
                    return Err(format!("There is no message #{parent} to reply to."));
                }
            }
            let mut contract_meta: Option<(&'static str, String, u64)> = None;
            if let Some((intent, topic)) = super::mailbox_policy::parse_structured_intent(body) {
                let run_key = st.seats.get(&self.key).map(|s| s.run);
                if let Some(run) = run_key.and_then(|rk| st.runs.get_mut(&rk))
                    && let Ok(seq) = run.contracts.post(self.name.as_ref(), intent, topic.clone(), body)
                {
                    contract_meta = Some((intent.label(), topic, seq));
                }
            }
            let (sent, relays) = self.post(&mut st, target, MessageKind::Message, body, reply_to, requires_ack)?;
            (sent, relays, contract_meta)
        };
        dispatch_relays(relays);
        let woken = sent.receipts.iter().filter(|(_, r)| *r == Receipt::Woken).count();
        let (intent, topic, seq) = match &contract_meta {
            Some((i, t, s)) => (Some(*i), Some(t.as_str()), Some(*s)),
            None => (None, None, None),
        };
        crate::flow::trace::emit_mail(&self.name, to.unwrap_or("thread"), "message", intent, topic, seq, woken, body.len());
        Ok(sent)
    }

    /// Where a reply to `parent` goes: its channel, or everyone else in its
    /// direct conversation.
    fn thread_target(&self, st: &mut State, parent: i64, filtered: bool) -> Result<Target, String> {
        let (_, run) = st.run_of(self.key)?;
        let original = run
            .store
            .message(parent)
            .map_err(db_error)?
            .filter(|msg| msg.session != run.session || msg.id > run.message_floor)
            .ok_or(format!("There is no message #{parent}."))?;
        if original.is_channel() {
            return st.resolve(self.key, &original.conversation, &[], filtered);
        }
        let others: Vec<&str> =
            original.conversation.trim_start_matches("dm:").split(',').filter(|name| !same_name(&self.name, name)).collect();
        st.resolve(self.key, &others.join(","), &[], filtered)
    }

    fn post(
        &self,
        st: &mut State,
        target: Target,
        kind: MessageKind,
        body: &str,
        reply_to: Option<i64>,
        requires_ack: bool,
    ) -> Result<(Sent, Vec<PendingRelay>), String> {
        self.post_with(st, target, kind, body, reply_to, requires_ack, false, &[])
    }

    /// `quiet`: stored and shown in the UI, but already read: no mailbox,
    /// no ping (a result the parent got some other way). Returns deferred
    /// remote relays to invoke after dropping the hub lock.
    #[allow(clippy::too_many_arguments)]
    fn post_with(
        &self,
        st: &mut State,
        target: Target,
        kind: MessageKind,
        body: &str,
        reply_to: Option<i64>,
        requires_ack: bool,
        quiet: bool,
        ask_chain: &[String],
    ) -> Result<(Sent, Vec<PendingRelay>), String> {
        let (channel, keys) = match target {
            Target::Channel { name, keys } => (Some(name), keys),
            Target::Direct(keys) => (None, keys),
        };
        if keys.is_empty() {
            return Err(format!("Nobody else is in {} yet.", channel.as_deref().unwrap_or("that conversation")));
        }
        let (me, run) = st.run_of(self.key)?;
        // Proxy seats can be renamed in-place across handle changes, so use the
        // live seat name rather than `self.name`.
        let sender_name = me.name.clone();
        let me_run = me.run;
        let sender_wire_name: Arc<str> = st.wire_name(self.key).map(Arc::from).unwrap_or_else(|| sender_name.clone());
        let recipients: Vec<(String, Arc<str>)> = keys
            .iter()
            .map(|key| {
                let seat = &st.seats[key];
                let session = st.runs.get(&seat.run).map_or_else(String::new, |run| run.session.clone());
                (session, seat.name.clone())
            })
            .collect();
        let names: Vec<&str> = recipients.iter().map(|(_, name)| &**name).collect();
        let to = channel.clone().unwrap_or_else(|| names.join(", "));
        let conversation = channel.clone().unwrap_or_else(|| {
            let mut everyone: Vec<&str> = names.iter().copied().chain([&*sender_name]).collect();
            everyone.sort_unstable_by_key(|name| name.to_ascii_lowercase());
            everyone.dedup();
            format!("dm:{}", everyone.join(","))
        });
        let at = now_ms();
        let message = NewMessage {
            session: &run.session,
            conversation: &conversation,
            from: &sender_name,
            to: &to,
            kind,
            body,
            reply_to,
            requires_ack,
            at,
        };
        let id = run.store.insert(&message, &recipients).map_err(db_error)?;
        if quiet {
            for (session, name) in &recipients {
                run.store.mark(session, name, &[id], Mark::Read, at).map_err(db_error)?;
            }
        }
        let mut runs = vec![me_run];
        let mut receipts = Vec::new();
        let mut relays = Vec::new();
        for key in &keys {
            let Some(seat) = st.seats.get_mut(key) else { continue };
            if let Some(proxy) = &seat.proxy {
                if !quiet {
                    relays.push(PendingRelay {
                        relay: proxy.relay.clone(),
                        id,
                        from: sender_wire_name.clone(),
                        kind,
                        body: body.to_owned(),
                        reply_to,
                        ask_chain: ask_chain.to_vec(),
                    });
                }
                receipts.push((seat.name.clone(), Receipt::Remote));
                continue;
            }
            if quiet {
                receipts.push((seat.name.clone(), Receipt::Queued));
                continue;
            }
            seat.pending.push_back(id);
            if seat.pending.len() > MAILBOX_CAP {
                let dropped = seat.pending.pop_front();
                log::debug!("flock: @{}'s mailbox is full; #{dropped:?} waits for `inbox`", seat.name);
            }
            if kind != MessageKind::Result {
                seat.mail += 1;
            }
            if is_urgent(kind, body) {
                seat.urgent += 1;
            }
            let receipt = match seat.presence {
                _ if seat.waiting > 0 => Receipt::Waiting,
                Presence::Working | Presence::Approval => Receipt::NextStep,
                Presence::Idle if seat.wake => Receipt::Woken,
                _ => Receipt::Queued,
            };
            receipts.push((seat.name.clone(), receipt));
            if let Some(notify) = &seat.notify {
                notify();
            }
            if !runs.contains(&seat.run) {
                runs.push(seat.run);
            }
        }
        st.version += 1;
        self.hub.changed.notify_all();
        // A message over a can-talk wire pulses it in the live view.
        if let Some(run) = st.runs.get(&runs[0])
            && let (Some(policy), Some(flow_run)) = (&run.talk, &run.flow_run)
        {
            let from = st.seats.get(&self.key).and_then(|seat| seat.node.clone());
            let mut pulsed: Vec<Arc<str>> = Vec::new();
            for key in &keys {
                let to = st.seats.get(key).and_then(|seat| seat.node.clone());
                if let Some(wire) = policy.wire(from.as_ref(), to.as_ref())
                    && !pulsed.contains(&wire)
                {
                    let label = excerpt(body, 60);
                    (run.emit)(Event::Flow(FlowEvent::Wire { run: flow_run.clone(), wire: wire.clone(), pulse: Pulse::Message, label }));
                    pulsed.push(wire);
                }
            }
        }
        // What agents of a flow run say is kept for its Runs tab.
        if let Some(flow_run) = runs.first().and_then(|run| st.runs.get(run)).and_then(|run| run.flow_run.clone()) {
            crate::flow::record::said(&flow_run, &sender_name, to.as_str(), kind, body);
        }
        for run in runs {
            if let Some(run) = st.runs.get(&run) {
                (run.emit)(Event::AgentMessage {
                    id: id.to_string().into(),
                    from: sender_name.clone(),
                    to: to.as_str().into(),
                    body: body.to_owned(),
                    at,
                    kind,
                    reply_to: reply_to.map(|parent| parent.to_string().into()),
                });
            }
        }
        Ok((Sent { id, channel, receipts }, relays))
    }

    /// The agent's messages (unread only, or the latest), waiting up to
    /// `wait` for one when none is unread. Unread ones are marked read.
    pub fn inbox(&self, unread_only: bool, limit: usize, wait: Duration, abort: &AbortSignal) -> Result<Vec<Stored>, String> {
        let deadline = Instant::now() + wait;
        let key = self.key;
        let name = self.name.clone();
        let mut failure = None;
        let found = self.hub.wait_for(key, deadline, abort, |st| {
            let (_, run) = match st.run_of(key) {
                Ok(found) => found,
                Err(error) => {
                    failure = Some(error);
                    return Some(Vec::new());
                }
            };
            match run.store.inbox_after(&run.session, &name, true, run.message_floor, limit) {
                Ok(unread) if !unread.is_empty() => Some(unread),
                Ok(_) => None,
                Err(error) => {
                    failure = Some(db_error(error));
                    Some(Vec::new())
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        if matches!(found, Waited::Aborted) {
            return Err("Aborted.".into());
        }
        let mut st = self.hub.lock();
        let (_, run) = st.run_of(key)?;
        let mut rows = run.store.inbox_after(&run.session, &name, unread_only, run.message_floor, limit).map_err(db_error)?;
        let unread: Vec<i64> = rows.iter().filter(|row| row.read_at.is_none()).map(|row| row.id).collect();
        let at = now_ms();
        run.store.mark(&run.session, &name, &unread, Mark::Read, at).map_err(db_error)?;
        for row in &mut rows {
            row.delivered_at.get_or_insert(at);
            row.read_at.get_or_insert(at);
        }
        if let Some(seat) = st.seats.get_mut(&key) {
            seat.pending.retain(|id| !unread.contains(id));
        }
        Ok(rows)
    }

    /// Acknowledge message `id` (one that was sent to this agent).
    pub fn ack(&self, id: i64) -> Result<Stored, String> {
        let st = self.hub.lock();
        let (_, run) = st.run_of(self.key)?;
        let msg = run
            .store
            .message(id)
            .map_err(db_error)?
            .filter(|msg| msg.session != run.session || msg.id > run.message_floor)
            .ok_or(format!("Message #{id} wasn't sent to you."))?;
        if !run.store.is_recipient(&run.session, &self.name, id).map_err(db_error)? {
            return Err(format!("Message #{id} wasn't sent to you."));
        }
        run.store.mark(&run.session, &self.name, &[id], Mark::Acked, now_ms()).map_err(db_error)?;
        Ok(msg)
    }

    /// Ask one agent `question` and block until it answers, `timeout`
    /// passes or `abort` fires. An agent of the run that finished already (in
    /// a user's flow, asked over a can-talk wire) comes back from its own
    /// transcript to answer (nothing after it runs again).
    pub fn ask(&self, to: &str, question: &str, timeout: Duration, abort: &AbortSignal) -> Result<Asked, String> {
        if question.trim().is_empty() {
            return Err("The question is empty.".into());
        }
        enum AskWait {
            Answered(i64),
            Failed(String),
            TargetGone,
        }
        let deadline = Instant::now() + timeout;
        let (slot, mut target, target_run, target_name, revive, mut guard, relays) = loop {
            let wait_for_revive: Option<(u64, String, Arc<str>)> = {
                let mut st = self.hub.lock();
                if let Some((key, reviver, revive)) = st.finished_peer(self.key, to) {
                    let target_seat = st.seat(key).ok_or("No such agent.")?;
                    let target_run = target_seat.run;
                    let target_name = target_seat.name.clone();
                    let revive_key = (target_run, target_name.to_ascii_lowercase());
                    if st.reviving.contains(&revive_key) {
                        // Another caller is already reviving this finished peer;
                        // wait for the revived live seat to join (or for that
                        // revival to end) rather than spawning a duplicate.
                        Some((target_run, revive_key.1, target_name))
                    } else {
                        let asker_node = st.wait_node(self.key).ok_or("You have left the Flock.")?;
                        let target_node = revive_key.clone();
                        if st.would_cycle(&asker_node, &target_node) {
                            return Err(format!(
                                "Cannot ask @{target_name}: @{target_name} is already waiting for an answer from you (cycle). \
                                 Answer their pending question first, or send a `message` instead."
                            ));
                        }
                        st.count_ask(self.key, key)?;
                        let ask_chain = st.collect_upstream_chain(self.key);
                        // A finished agent's mailbox is gone: the question is kept (and
                        // shown) and goes to it as its instruction.
                        let (sent, relays) = self.post_with(
                            &mut st,
                            Target::Direct(vec![key]),
                            MessageKind::Question,
                            question,
                            None,
                            false,
                            true,
                            &ask_chain,
                        )?;
                        let slot = (store_key(st.run_of(self.key)?.1), sent.id);
                        st.asks.insert(slot, AskOutcome::Pending);
                        st.waiting_on.entry(asker_node.clone()).or_default().push((slot, target_node));
                        st.reviving.insert(revive_key.clone());
                        let revive_guard =
                            ReviveGuard { hub: self.hub.clone(), key: revive_key, finished: Arc::new(AtomicBool::new(false)) };
                        let guard = AskGuard { hub: self.hub.clone(), slot, asker: asker_node, active: true };
                        break (slot, key, target_run, target_name, Some((reviver, revive, revive_guard)), guard, relays);
                    }
                } else {
                    let key = match st.resolve(self.key, to, &[], true)? {
                        Target::Direct(keys) if keys.len() == 1 => keys[0],
                        _ => return Err("Ask one agent (a name or @parent); for many, `message` a channel instead.".into()),
                    };
                    let asker_node = st.wait_node(self.key).ok_or("You have left the Flock.")?;
                    let target_seat = st.seat(key).ok_or("No such agent.")?;
                    if st.is_conductor_root(target_seat) {
                        return Err(format!("@{} is the flow conductor and does not answer questions.", target_seat.name));
                    }
                    let target_run = target_seat.run;
                    let target_name = target_seat.name.clone();
                    let target_node = (target_run, target_name.to_ascii_lowercase());
                    if st.would_cycle(&asker_node, &target_node) {
                        return Err(format!(
                            "Cannot ask @{target_name}: @{target_name} is already waiting for an answer from you (cycle). \
                             Answer their pending question first, or send a `message` instead."
                        ));
                    }
                    st.count_ask(self.key, key)?;
                    let ask_chain = st.collect_upstream_chain(self.key);
                    let (sent, relays) = self.post_with(
                        &mut st,
                        Target::Direct(vec![key]),
                        MessageKind::Question,
                        question,
                        None,
                        false,
                        false,
                        &ask_chain,
                    )?;
                    let slot = (store_key(st.run_of(self.key)?.1), sent.id);
                    st.asks.insert(slot, AskOutcome::Pending);
                    st.waiting_on.entry(asker_node.clone()).or_default().push((slot, target_node));
                    let guard = AskGuard { hub: self.hub.clone(), slot, asker: asker_node, active: true };
                    break (slot, key, target_run, target_name, None, guard, relays);
                }
            };
            if let Some((run, lower, target_name)) = wait_for_revive {
                let waited = self.hub.wait_for(self.key, deadline, abort, |st| {
                    let live_now = st
                        .seats
                        .values()
                        .any(|seat| seat.run == run && seat.presence != Presence::Done && seat.name.eq_ignore_ascii_case(&lower));
                    (live_now || !st.reviving.contains(&(run, lower.clone()))).then_some(())
                });
                match waited {
                    Waited::Got(()) => continue,
                    Waited::TimedOut => return Err(format!("@{target_name} did not finish reviving in time.")),
                    Waited::Aborted => return Err("Aborted.".into()),
                }
            }
        };
        // Dispatch remote relays AFTER releasing the hub lock and after
        // registering `st.asks` + `st.waiting_on`.
        dispatch_relays(relays);
        let qid = slot.1;
        let mut revived = revive.map(|(reviver, revive, revive_guard)| {
            self.revive(reviver, Revive { question: qid, body: question.to_owned(), ..revive }, revive_guard)
        });
        let waited = loop {
            let waited = self.hub.wait_for(self.key, deadline, abort, |st| match st.asks.get(&slot) {
                Some(AskOutcome::Answered(answer)) => Some(AskWait::Answered(*answer)),
                Some(AskOutcome::Failed(reason)) => Some(AskWait::Failed(reason.clone())),
                _ if revived.as_ref().map_or(!st.live(target), |done| done.load(Ordering::SeqCst)) => Some(AskWait::TargetGone),
                _ => None,
            });
            // It was just finishing: it comes back to answer all the same (or
            // re-delivers to a concurrent revival's live seat without racing).
            if matches!(waited, Waited::Got(AskWait::TargetGone)) && revived.is_none() {
                enum Recovery {
                    Settled(Waited<AskWait>),
                    Redelivered,
                    Revive(Reviver, Revive, ReviveGuard),
                    WaitForRevive(u64, String),
                    Gone,
                }
                let mut recovered = None;
                let mut retry_outer = false;
                loop {
                    let step = {
                        let mut st = self.hub.lock();
                        match st.asks.get(&slot) {
                            Some(AskOutcome::Answered(answer)) => Recovery::Settled(Waited::Got(AskWait::Answered(*answer))),
                            Some(AskOutcome::Failed(reason)) => Recovery::Settled(Waited::Got(AskWait::Failed(reason.clone()))),
                            _ => {
                                let lower = target_name.to_ascii_lowercase();
                                let same_run = st.seat(self.key).is_some_and(|me| me.run == target_run);
                                let live_key = same_run
                                    .then(|| {
                                        st.seats
                                            .iter()
                                            .find(|(key, seat)| {
                                                **key != target
                                                    && seat.run == target_run
                                                    && seat.proxy.is_none()
                                                    && seat.presence != Presence::Done
                                                    && seat.name.eq_ignore_ascii_case(&lower)
                                                    && st.may_talk(self.key, **key)
                                            })
                                            .map(|(key, _)| *key)
                                    })
                                    .flatten();
                                if let Some(new_key) = live_key {
                                    if let Some(seat) = st.seats.get_mut(&new_key) {
                                        if !seat.pending.contains(&qid) {
                                            seat.pending.push_back(qid);
                                            seat.mail += 1;
                                            seat.urgent += 1;
                                        }
                                        if let Some(notify) = &seat.notify {
                                            notify();
                                        }
                                    }
                                    st.version += 1;
                                    target = new_key;
                                    Recovery::Redelivered
                                } else if let Some((peer_key, reviver, revive)) = st.finished_peer(self.key, to) {
                                    let revive_key = (st.seats[&peer_key].run, revive.name.to_ascii_lowercase());
                                    if st.reviving.contains(&revive_key) {
                                        Recovery::WaitForRevive(revive_key.0, revive_key.1)
                                    } else {
                                        if let Ok((_, run)) = st.run_of(self.key) {
                                            let _ = run.store.mark(&run.session, &revive.name, &[qid], Mark::Read, now_ms());
                                        }
                                        st.reviving.insert(revive_key.clone());
                                        let revive_guard = ReviveGuard {
                                            hub: self.hub.clone(),
                                            key: revive_key,
                                            finished: Arc::new(AtomicBool::new(false)),
                                        };
                                        Recovery::Revive(reviver, revive, revive_guard)
                                    }
                                } else {
                                    Recovery::Gone
                                }
                            }
                        }
                    };
                    match step {
                        Recovery::Settled(outcome) => {
                            recovered = Some(outcome);
                            break;
                        }
                        Recovery::Redelivered => {
                            self.hub.changed.notify_all();
                            retry_outer = true;
                            break;
                        }
                        Recovery::Revive(reviver, revive, revive_guard) => {
                            revived =
                                Some(self.revive(reviver, Revive { question: qid, body: question.to_owned(), ..revive }, revive_guard));
                            retry_outer = true;
                            break;
                        }
                        Recovery::WaitForRevive(run, lower) => {
                            let wait = self.hub.wait_for(self.key, deadline, abort, |st| match st.asks.get(&slot) {
                                Some(AskOutcome::Answered(_) | AskOutcome::Failed(_)) => Some(()),
                                _ => {
                                    let live_now = st.seats.iter().any(|(&key, seat)| {
                                        key != target
                                            && seat.run == run
                                            && seat.proxy.is_none()
                                            && seat.presence != Presence::Done
                                            && seat.name.eq_ignore_ascii_case(&lower)
                                    });
                                    (live_now || !st.reviving.contains(&(run, lower.clone()))).then_some(())
                                }
                            });
                            match wait {
                                Waited::Got(()) => continue,
                                Waited::TimedOut => {
                                    recovered = Some(Waited::TimedOut);
                                    break;
                                }
                                Waited::Aborted => {
                                    recovered = Some(Waited::Aborted);
                                    break;
                                }
                            }
                        }
                        Recovery::Gone => break,
                    }
                }
                if let Some(outcome) = recovered {
                    break outcome;
                }
                if retry_outer {
                    continue;
                }
            }
            break waited;
        };
        let mut st = self.hub.lock();
        guard.finish(&mut st);
        match waited {
            Waited::Got(AskWait::Answered(answer)) => {
                let (_, run) = st.run_of(self.key)?;
                let rows = run.store.received(&run.session, &self.name, &[answer]).map_err(db_error)?;
                run.store.mark(&run.session, &self.name, &[answer], Mark::Read, now_ms()).map_err(db_error)?;
                if let Some(seat) = st.seats.get_mut(&self.key) {
                    seat.pending.retain(|id| *id != answer);
                }
                let answer = rows.into_iter().next().ok_or("The answer went missing.")?;
                Ok(Asked::Answered { question: qid, answer })
            }
            Waited::Got(AskWait::Failed(reason)) => Err(reason),
            Waited::Got(AskWait::TargetGone) => {
                let current_name = st.seat(target).map_or(target_name, |seat| seat.name.clone());
                Err(format!("@{current_name} finished without answering question #{qid}."))
            }
            Waited::TimedOut => {
                let current_name = st.seat(target).map_or(target_name, |seat| seat.name.clone());
                Ok(Asked::TimedOut { question: qid, to: current_name })
            }
            Waited::Aborted => Err("Aborted.".into()),
        }
    }

    /// Run `revive` on a thread of its own (the revived agent answers on the
    /// bus; a late answer reaches the asker like any message); set once it
    /// ended (or if `reviver` panics / thread spawn fails, via `guard`).
    fn revive(&self, reviver: Reviver, revive: Revive, guard: ReviveGuard) -> Arc<AtomicBool> {
        let done = guard.finished.clone();
        let name = revive.name.clone();
        let spawned = std::thread::Builder::new().name("dove-flock-revive".into()).spawn(move || {
            let _guard = guard;
            reviver(revive);
        });
        if let Err(error) = spawned {
            log::error!("flock: can't bring @{name} back to answer: {error}");
        }
        done
    }

    /// A revived agent's result answers `question` when it didn't call
    /// `answer` itself.
    pub fn answer_unless_answered(&self, question: i64, text: &str) {
        let open = {
            let st = self.hub.lock();
            st.run_of(self.key).is_ok_and(|(_, run)| run.store.answer_of(question).is_ok_and(|answer| answer.is_none()))
        };
        if open && let Err(error) = self.answer(question, text) {
            log::warn!("flock: @{} couldn't answer #{question}: {error}", self.name);
        }
    }

    /// Answer question `question` (one asked of this agent).
    pub fn answer(&self, question: i64, text: &str) -> Result<Sent, String> {
        self.answer_as(question, text, true, |_| {})
    }

    /// `own`: only a question asked of this agent. A proxy answers for its
    /// teammate's dove, which may have routed the question elsewhere.
    /// `posted` runs before the bus lets go, so before anyone can reply.
    fn answer_as(&self, question: i64, text: &str, own: bool, posted: impl FnOnce(&Sent)) -> Result<Sent, String> {
        if text.trim().is_empty() {
            return Err("The answer is empty.".into());
        }
        let (sent, relays) = {
            let mut st = self.hub.lock();
            let (me, run) = st.run_of(self.key)?;
            let sender_name = me.name.clone();
            let team_root = run.team_root.clone();
            let asked = run.store.message(question).map_err(db_error)?.ok_or(format!("There is no question #{question}."))?;
            if own && asked.session == run.session && asked.id <= run.message_floor {
                return Err(format!("There is no question #{question}."));
            }
            if asked.kind != MessageKind::Question {
                return Err(format!("#{question} isn't a question; reply with `message` and `reply_to` instead."));
            }
            if own {
                if !run.store.is_recipient(&run.session, &sender_name, question).map_err(db_error)? {
                    return Err(format!("Question #{question} was asked of someone else."));
                }
            } else {
                // Cross-repo isolation: a Live Share proxy may only answer a
                // question sent to this team bridge's session (and whose asker
                // belongs to the bridge's repository).
                if !run.store.has_recipient_in_session(&run.session, question).map_err(db_error)? {
                    return Err(format!("Question #{question} wasn't asked of this Live Share session."));
                }
                if let Some(root) = team_root.as_deref()
                    && let Some((_, asker_run)) = st.runs.iter().find(|(_, r)| r.session == asked.session)
                    && !asker_run.team
                    && !asker_run.matches_repo(root)
                {
                    return Err(format!("Question #{question} belongs to another repository."));
                }
            }
            if run.store.answer_of(question).map_err(db_error)?.is_some() {
                return Err(format!("Question #{question} is answered already."));
            }
            run.store.mark(&run.session, &sender_name, &[question], Mark::Acked, now_ms()).map_err(db_error)?;
            let slot = (store_key(run), question);
            // Whoever asked could reach this agent, so the answer reaches them:
            // by its run and name (a worker of another run, or a teammate's
            // agent, isn't reachable by name), else by address.
            let asker = match st.seat_named(&asked.session, &asked.from) {
                Some(key) => Target::Direct(vec![key]),
                None => st.resolve(self.key, &asked.from, &[], false)?,
            };
            let (sent, relays) = self.post(&mut st, asker, MessageKind::Answer, text, Some(question), false)?;
            if let Some(outcome) = st.asks.get_mut(&slot) {
                *outcome = AskOutcome::Answered(sent.id);
                // Clear the wait edge immediately so the answerer can ask the
                // original asker right away without racing the asker's wakeup.
                st.clear_wait_edge(slot);
            }
            for chains in st.incoming_ask_chains.values_mut() {
                chains.retain(|ask| ask.question_id != question);
            }
            posted(&sent);
            (sent, relays)
        };
        dispatch_relays(relays);
        Ok(sent)
    }

    // ----- Live Share proxies -----

    /// Update what this proxy shows of its teammate's agent, renaming the
    /// proxy seat in-place if the teammate's handle changed so active
    /// `ask_agent` waits stay intact.
    pub fn update_remote(&self, new_name: &str, remote: Remote) {
        let mut st = self.hub.lock();
        let Some(run) = st.seats.get(&self.key).filter(|seat| seat.proxy.is_some()).map(|seat| seat.run) else {
            return;
        };
        let old_name = st.seats[&self.key].name.clone();
        let mut unique: Arc<str> = new_name.into();
        let mut n = 2;
        while st.seats.iter().any(|(other_key, seat)| *other_key != self.key && seat.run == run && seat.name.eq_ignore_ascii_case(&unique))
        {
            unique = format!("{new_name}-{n}").into();
            n += 1;
        }
        let renamed = *old_name != *unique;
        if renamed {
            // Clear any stale prior name on sibling proxies if a handle was reused.
            for (other_key, seat) in st.seats.iter_mut() {
                if *other_key != self.key && seat.run == run {
                    seat.prior_names.retain(|prior| !prior.eq_ignore_ascii_case(&unique));
                }
            }
            if let Some(seat) = st.seats.get_mut(&self.key) {
                if !seat.prior_names.iter().any(|prior| prior.eq_ignore_ascii_case(&old_name)) {
                    if seat.prior_names.len() >= MAX_PRIOR_NAMES {
                        seat.prior_names.remove(0);
                    }
                    seat.prior_names.push(old_name.clone());
                }
                seat.prior_names.retain(|prior| !prior.eq_ignore_ascii_case(&unique));
                seat.name = unique.clone();
            }
            let old_lower = old_name.to_ascii_lowercase();
            let new_lower = unique.to_ascii_lowercase();
            for edges in st.waiting_on.values_mut() {
                for (_, target) in edges.iter_mut() {
                    if target.0 == run && target.1 == old_lower {
                        target.1 = new_lower.clone();
                    }
                }
            }
        }
        if let Some(seat) = st.seats.get_mut(&self.key)
            && let Some(proxy) = &mut seat.proxy
        {
            seat.role = remote.role.as_str().into();
            proxy.remote = remote;
        }
        if renamed {
            st.version += 1;
            drop(st);
            self.hub.changed.notify_all();
        }
    }

    /// Mail from this proxy's teammate's agent for `to` on this dove, strictly
    /// scoped to this team bridge's repository: the one live local agent so
    /// named, else the local leads of that repository. `reply_to` is kept only
    /// when it belongs to this repository/team session. `posted` runs before
    /// the bus lets go, so before anyone can read or answer it.
    pub fn deliver(
        &self,
        to: &str,
        kind: MessageKind,
        body: &str,
        reply_to: Option<i64>,
        posted: impl FnOnce(&Sent),
    ) -> Result<Sent, String> {
        if body.trim().is_empty() {
            return Err("The message is empty.".into());
        }
        if super::mailbox_policy::zero_ack_enabled() && super::mailbox_policy::is_low_signal_ack(body) {
            return Err(
                "Zero-Ack Law: low-signal acknowledgement suppressed; send only substantive CONTRACT, QUERY, ANSWER, or BLOCKER updates."
                    .into(),
            );
        }
        let (sent, relays) = {
            let mut st = self.hub.lock();
            let (me, run) = st.run_of(self.key)?;
            let team_run = me.run;
            let team_root = run.team_root.clone();
            let keys = st.local_target(team_run, to)?;
            let reply_to = match reply_to {
                Some(id) => match run.store.message(id).map_err(db_error)? {
                    Some(msg)
                        if msg.session == run.session
                            || team_root.as_deref().is_some_and(|root| {
                                st.runs.values().any(|r| !r.team && r.session == msg.session && r.matches_repo(root))
                            }) =>
                    {
                        Some(id)
                    }
                    _ => None,
                },
                None => None,
            };
            let (sent, relays) = self.post(&mut st, Target::Direct(keys), kind, body, reply_to, false)?;
            posted(&sent);
            (sent, relays)
        };
        dispatch_relays(relays);
        Ok(sent)
    }

    /// Deliver a remote [`MessageKind::Question`] to `to` within this bridge's
    /// repository, rejecting immediately with [`RemoteDeliverError::Cycle`] if
    /// any target is already waiting (directly or transitively) on an identity
    /// in `incoming_chain`.
    pub fn deliver_question(
        &self,
        to: &str,
        body: &str,
        incoming_chain: Vec<String>,
        my_peer_id: Option<&str>,
        posted: impl FnOnce(&Sent),
    ) -> Result<Sent, RemoteDeliverError> {
        if body.trim().is_empty() {
            return Err(RemoteDeliverError::Other("The message is empty.".into()));
        }
        let (sent, relays) = {
            let mut st = self.hub.lock();
            let team_run = st.run_of(self.key).map_err(RemoteDeliverError::Other)?.0.run;
            let keys = st.local_target(team_run, to).map_err(RemoteDeliverError::Other)?;
            for &key in &keys {
                if let Some(reason) = st.detect_remote_cycle(key, &incoming_chain, my_peer_id) {
                    return Err(RemoteDeliverError::Cycle(reason));
                }
            }
            let (sent, relays) = self
                .post(&mut st, Target::Direct(keys.clone()), MessageKind::Question, body, None, false)
                .map_err(RemoteDeliverError::Other)?;
            let now = Instant::now();
            for key in keys {
                let list = st.incoming_ask_chains.entry(key).or_default();
                list.retain(|ask| now.duration_since(ask.received_at) <= ASK_CHAIN_TTL);
                list.push(IncomingAsk { question_id: sent.id, from_seat: self.key, chain: incoming_chain.clone(), received_at: now });
            }
            posted(&sent);
            (sent, relays)
        };
        dispatch_relays(relays);
        Ok(sent)
    }

    /// This proxy's teammate's agent answers question `question` asked on
    /// this dove; `posted` as for [`Member::deliver`].
    pub fn remote_answer(&self, question: i64, text: &str, posted: impl FnOnce(&Sent)) -> Result<Sent, String> {
        self.answer_as(question, text, false, posted)
    }

    /// Pass the claimed task (if any) and `summary` to `to`, moving the claim.
    pub fn handoff(&self, to: &str, summary: &str) -> Result<(Sent, Option<BoardTask>), String> {
        if summary.trim().is_empty() {
            return Err("Summarize the state of the work for the next agent.".into());
        }
        let (sent, task, relays) = {
            let mut st = self.hub.lock();
            let target = match st.resolve(self.key, to, &[], true)? {
                Target::Direct(keys) if keys.len() == 1 => keys[0],
                _ => return Err("Hand off to one agent.".into()),
            };
            let (me, run) = st.run_of(self.key)?;
            if st.seats[&target].run != me.run {
                return Err("Hand off within your run.".into());
            }
            let target_name = st.seats[&target].name.clone();
            let task = run.store.claimed_by_after(&run.session, &self.name, run.task_floor).map_err(db_error)?;
            let mut body = String::new();
            if let Some(task) = &task {
                if let Some(held) = run.store.claimed_by_after(&run.session, &target_name, run.task_floor).map_err(db_error)? {
                    return Err(format!(
                        "@{target_name} already holds {} \"{}\"; it must finish or release it first.",
                        held.id, held.title
                    ));
                }
                let number = parse_task_ref(&task.id).unwrap_or_default();
                let note = format!("Handed from @{} to @{target_name}.", self.name);
                run.store
                    .set_task(&run.session, number, TaskState::Claimed, Some(&target_name), Some(&note), now_ms())
                    .map_err(db_error)?;
                body.push_str(&format!("Handoff: {} \"{}\" is now yours.\n", task.id, task.title));
                if let Some(detail) = task.detail.as_deref().filter(|d| !d.trim().is_empty()) {
                    body.push_str(&format!("Task: {detail}\n"));
                }
                body.push('\n');
            }
            body.push_str(summary.trim());
            let (sent, relays) = self.post(&mut st, Target::Direct(vec![target]), MessageKind::Handoff, &body, None, false)?;
            if task.is_some()
                && let Ok((_, run)) = st.run_of(self.key)
            {
                emit_board(run);
            }
            (sent, task, relays)
        };
        dispatch_relays(relays);
        Ok((sent, task))
    }

    // ----- the board -----

    pub fn tasks(&self) -> Result<Vec<BoardTask>, String> {
        let (store, session, task_floor, hearable) = {
            let st = self.hub.lock();
            let (_, run) = st.run_of(self.key)?;
            let hearable = st.hearable_names(self.key)?;
            (run.store.clone(), run.session.clone(), run.task_floor, hearable)
        };
        visible_tasks_from(&store, &session, task_floor, hearable.as_ref()).map_err(db_error)
    }

    pub fn task_add(&self, items: &[(String, Option<String>)]) -> Result<Vec<BoardTask>, String> {
        if items.is_empty() || items.iter().any(|(title, _)| title.trim().is_empty()) {
            return Err("Every task needs a title.".into());
        }
        let st = self.hub.lock();
        let (_, run) = st.run_of(self.key)?;
        let mut added = Vec::new();
        for (title, detail) in items {
            let detail = detail.as_deref().map(str::trim).filter(|d| !d.is_empty());
            added.push(run.store.task_add(&run.session, title.trim(), detail, &self.name, now_ms()).map_err(db_error)?);
        }
        emit_board(run);
        Ok(added)
    }

    /// Put the loose ends this agent hands in on the board, naming it; one
    /// that is open there already isn't added again. What its parent reads
    /// of them, with its result.
    pub fn leave_open(&self, ends: &[String]) -> Option<String> {
        if ends.is_empty() {
            return None;
        }
        let mut st = self.hub.lock();
        let run = st.seats.get(&self.key)?.run;
        let run = st.runs.get_mut(&run)?;
        let mut open: Vec<BoardTask> = run.store.tasks_after(&run.session, run.task_floor).unwrap_or_default();
        open.retain(|task| task.status == TaskState::Open);
        let mut listed = Vec::new();
        for end in ends {
            let title = clip(end, LOOSE_END_CHARS);
            if let Some(task) = open.iter().find(|task| task.title == title) {
                listed.push(item(task));
                continue;
            }
            let whole = if title == *end { String::new() } else { format!("{end}\n") };
            let detail = format!("{whole}Left open by @{}.", self.name);
            match run.store.task_add(&run.session, &title, Some(&detail), &self.name, now_ms()) {
                Ok(task) => {
                    listed.push(item(&task));
                    run.left_open.extend(parse_task_ref(&task.id));
                    open.push(task);
                }
                Err(error) => {
                    log::warn!("flock: can't put a loose end of @{} on the board: {error:#}", self.name);
                    listed.push(format!("\"{title}\""));
                }
            }
        }
        emit_board(run);
        Some(format!(
            "Left open, now on the board: {}. Hand each out, do it, or `task_release` it with `drop: true`; tell the user of what stays.",
            listed.join("; ")
        ))
    }

    /// For a root ending its turn with `reply`, once none of its agents is at
    /// work: the items they left open that are still open and that `reply`
    /// doesn't name. Said once an item.
    pub fn unsaid_items(&self, reply: &str) -> Option<String> {
        let mut st = self.hub.lock();
        let run = st.seats.get(&self.key).filter(|seat| seat.parent.is_none())?.run;
        if st.members(run).into_iter().any(|key| key != self.key && st.live(key)) {
            return None;
        }
        let run = st.runs.get_mut(&run)?;
        let left = std::mem::take(&mut run.left_open);
        if left.is_empty() {
            return None;
        }
        let names = |id: &str| reply.split(|c: char| !c.is_alphanumeric() && c != '-').any(|word| word.eq_ignore_ascii_case(id));
        let board = run.store.tasks_after(&run.session, run.task_floor).unwrap_or_default();
        let unsaid: Vec<String> = board
            .iter()
            .filter(|task| task.status == TaskState::Open && parse_task_ref(&task.id).is_some_and(|number| left.contains(&number)))
            .filter(|task| !names(&task.id) && !reply.contains(&task.title))
            .map(item)
            .collect();
        (!unsaid.is_empty()).then(|| {
            format!(
                "<system-reminder>\nYour agents left this open, and your reply doesn't say what becomes of it: {}.\nIf it belongs to \
                 what the user asked, hand it out or do it now. Else `task_release` it with `drop: true` when it doesn't matter, or \
                 tell the user in a line that it stays open; don't repeat the rest of your reply.\n</system-reminder>",
                unsaid.join("; ")
            )
        })
    }

    pub fn task_claim(&self, id: &str) -> Result<BoardTask, String> {
        let number = parse_task_ref(id).ok_or(format!("`{id}` isn't a task id (T-3)."))?;
        let st = self.hub.lock();
        let (_, run) = st.run_of(self.key)?;
        if number <= run.task_floor {
            return Err(format!("There is no {} on the board (`tasks` lists it).", task_ref(number)));
        }
        if run.talk.is_some()
            && let Some((task, created_by)) = run.store.task_with_creator(&run.session, number).map_err(db_error)?
            && !st.task_visible(self.key, &task, &created_by)
        {
            return Err(format!("There is no {} on the board (`tasks` lists it).", task_ref(number)));
        }
        if let Some(held) = run.store.claimed_by_after(&run.session, &self.name, run.task_floor).map_err(db_error)?
            && parse_task_ref(&held.id) != Some(number)
        {
            return Err(format!(
                "You already hold {} \"{}\"; `task_done` or `task_release` it first (one claim at a time).",
                held.id, held.title
            ));
        }
        match run.store.claim(&run.session, number, &self.name, now_ms()).map_err(db_error)? {
            Claim::Claimed => emit_board(run),
            Claim::Yours => {}
            Claim::HeldBy(holder) => return Err(format!("{} is already claimed by @{holder}; pick another open task.", task_ref(number))),
            Claim::Closed(state) => return Err(format!("{} is {}; pick an open task.", task_ref(number), state_name(state))),
            Claim::Missing => return Err(format!("There is no {} on the board (`tasks` lists it).", task_ref(number))),
        }
        run.store.task(&run.session, number).map_err(db_error)?.ok_or("The task went missing.".into())
    }

    pub fn task_done(&self, id: &str, note: Option<&str>) -> Result<BoardTask, String> {
        self.close_task(id, note, TaskState::Done)
    }

    /// Give a task back (`open`), or drop it.
    pub fn task_release(&self, id: &str, note: Option<&str>, drop: bool) -> Result<BoardTask, String> {
        self.close_task(id, note, if drop { TaskState::Dropped } else { TaskState::Open })
    }

    fn close_task(&self, id: &str, note: Option<&str>, to: TaskState) -> Result<BoardTask, String> {
        let number = parse_task_ref(id).ok_or(format!("`{id}` isn't a task id (T-3)."))?;
        let st = self.hub.lock();
        let (me, run) = st.run_of(self.key)?;
        if number <= run.task_floor {
            return Err(format!("There is no {}.", task_ref(number)));
        }
        let (task, created_by) =
            run.store.task_with_creator(&run.session, number).map_err(db_error)?.ok_or(format!("There is no {}.", task_ref(number)))?;
        let orchestrator = me.parent.is_none();
        let mine = task.status == TaskState::Claimed && task.claimed_by.as_deref() == Some(&*self.name);
        if !mine && !orchestrator {
            if run.talk.is_some() && !st.task_visible(self.key, &task, &created_by) {
                return Err(format!("There is no {}.", task_ref(number)));
            }
            return Err(match (task.status, &task.claimed_by) {
                (TaskState::Claimed, Some(holder)) => format!("{} is claimed by @{holder}, not you.", task.id),
                (TaskState::Open, _) => format!("{} isn't claimed; `task_claim` it first.", task.id),
                (state, _) => format!("{} is {} already.", task.id, state_name(state)),
            });
        }
        let holder = match to {
            TaskState::Done => Some(task.claimed_by.as_deref().unwrap_or(&self.name).to_owned()),
            _ => None,
        };
        let note = note.map(str::trim).filter(|note| !note.is_empty());
        run.store.set_task(&run.session, number, to, holder.as_deref(), note, now_ms()).map_err(db_error)?;
        emit_board(run);
        run.store.task(&run.session, number).map_err(db_error)?.ok_or("The task went missing.".into())
    }

    // ----- presence -----

    /// `agents`: everyone in the run, its channels and the board, plus
    /// other runs' roots and teammates' agents (Live Share, scoped to the same
    /// repository). Snapshots in-memory hub state first and drops the hub lock
    /// before querying SQLite.
    pub fn roster(&self) -> Result<String, String> {
        struct MemberSnap {
            key: u64,
            name: Arc<str>,
            role: Arc<str>,
            model: Arc<str>,
            relation: &'static str,
            status: &'static str,
            live: bool,
            is_root: bool,
            root_files: Vec<String>,
        }
        let (
            store,
            session,
            task_floor,
            work_ask,
            work_now,
            place,
            wired,
            hearable,
            members,
            earlier,
            channels,
            neighbor_lines,
            others,
            teammates,
        ) = {
            let st = self.hub.lock();
            let (me, run) = st.run_of(self.key)?;
            let hearable = st.hearable_names(self.key)?;
            let mut members = Vec::new();
            let mut earlier = Vec::new();
            for key in st.members(me.run).into_iter().filter(|key| *key == self.key || st.may_talk(self.key, *key)) {
                let seat = &st.seats[&key];
                if seat.earlier {
                    earlier.push(format!("@{}", seat.name));
                    continue;
                }
                let relation = if key == self.key {
                    " (you)"
                } else if Some(key) == me.parent {
                    " (your parent)"
                } else if seat.parent == Some(self.key) {
                    " (your worker)"
                } else if seat.parent.is_some() && seat.parent == me.parent {
                    " (sibling)"
                } else {
                    ""
                };
                let is_root = seat.parent.is_none();
                let root_files = if is_root && key != self.key { run.work.files_of(&seat.name) } else { Vec::new() };
                members.push(MemberSnap {
                    key,
                    name: seat.name.clone(),
                    role: seat.role.clone(),
                    model: seat.model.clone(),
                    relation,
                    status: status_name(seat),
                    live: seat.presence != Presence::Done,
                    is_root,
                    root_files,
                });
            }
            let channels: Vec<(String, Vec<String>)> = run
                .channels
                .iter()
                .filter(|(_, set)| run.talk.is_none() || set.contains(&self.key))
                .map(|(name, set)| {
                    let names = set
                        .iter()
                        .filter(|key| **key == self.key || st.may_talk(self.key, **key))
                        .filter_map(|key| st.seat(*key))
                        .map(|seat| format!("@{}", seat.name))
                        .collect();
                    (name.clone(), names)
                })
                .collect();
            let neighbors = st.neighbors(me.run);
            let neighbor_lines: Vec<String> =
                neighbors.iter().take(NEIGHBORS_SHOWN).filter_map(|other| st.neighbor_line(me.run, *other)).collect();
            let shown = &neighbors[..neighbors.len().min(NEIGHBORS_SHOWN)];
            let others: Vec<String> = st
                .seats
                .values()
                .filter(|seat| {
                    seat.parent.is_none()
                        && seat.run != me.run
                        && seat.proxy.is_none()
                        && !st.is_conductor_root(seat)
                        && !shown.contains(&seat.run)
                })
                .map(|seat| format!("@{}", seat.name))
                .collect();
            let mut teammates: Vec<(Arc<str>, Arc<str>, Remote)> = st
                .seats
                .values()
                .filter(|seat| st.proxy_visible_to(me.run, seat))
                .filter_map(|seat| Some((seat.name.clone(), seat.role.clone(), seat.proxy.as_ref()?.remote.clone())))
                .collect();
            teammates.sort_by(|a, b| (&a.2.owner, !a.2.lead, &a.0).cmp(&(&b.2.owner, !b.2.lead, &b.0)));
            (
                run.store.clone(),
                run.session.clone(),
                run.task_floor,
                run.work.ask.clone(),
                run.work.now.clone(),
                run.work.place.clone(),
                run.talk.is_some(),
                hearable,
                members,
                earlier,
                channels,
                neighbor_lines,
                others,
                teammates,
            )
        };

        // Run SQLite lookups outside the hub mutex.
        let saved = store.saved_agents(&session).unwrap_or_default();
        let tasks = visible_tasks_from(&store, &session, task_floor, hearable.as_ref()).unwrap_or_default();
        let distant = match &place {
            Some(place) => {
                let mut rows = store.distant(&place.project).unwrap_or_else(|error| {
                    log::warn!("flock: can't read what other doves are doing: {error:#}");
                    Vec::new()
                });
                rows.retain(|task| task.session != session);
                rows
            }
            None => Vec::new(),
        };

        let mut out = format!("You are @{}.\n", self.name);
        for member in &members {
            out.push_str(&format!("- @{}{} — {}, {}", member.name, member.relation, member.role, member.status));
            if !member.model.is_empty() {
                out.push_str(&format!(", {}", member.model));
            }
            if member.live
                && let Some(task) =
                    tasks.iter().find(|task| task.status == TaskState::Claimed && task.claimed_by.as_deref() == Some(&*member.name))
            {
                out.push_str(&format!(" — holds {} \"{}\"", task.id, task.title));
            }
            if member.key != self.key {
                let given = |text: &str| (member.live && !text.is_empty()).then(|| text.to_owned());
                let (task, now, files) = match saved.iter().find(|agent| same_name(&agent.name, &member.name)) {
                    Some(agent) => (given(&agent.task), agent.activity.as_deref().and_then(given), agent.files.clone()),
                    None if member.is_root => (given(&work_ask), given(&work_now), member.root_files.clone()),
                    None => (None, None, Vec::new()),
                };
                out.push_str(&doing(task.as_deref(), now.as_deref(), &files));
            }
            out.push('\n');
        }
        // (In a user's flow they can't be asked.)
        let mut earlier = earlier;
        if !earlier.is_empty() && !wired {
            earlier.reverse();
            out.push_str(&format!("Finished before dove restarted (`ask_agent` brings one back to answer): {}.\n", few(&earlier)));
        }
        out.push_str("Channels: #flock (everyone)");
        for (name, names) in &channels {
            out.push_str(&format!(", {name} ({})", names.join(" ")));
        }
        out.push('\n');
        if !tasks.is_empty() {
            let count = |state| tasks.iter().filter(|task| task.status == state).count();
            out.push_str(&format!(
                "Board: {} open, {} claimed, {} done, {} dropped (`tasks` lists them).\n",
                count(TaskState::Open),
                count(TaskState::Claimed),
                count(TaskState::Done),
                count(TaskState::Dropped)
            ));
        }
        if !neighbor_lines.is_empty() {
            out.push_str("Other tasks in this project (`message` one by name before work that would touch its files):\n");
            for line in &neighbor_lines {
                out.push_str(line);
            }
        }
        if !distant.is_empty() {
            let mut mine_work = Work::default();
            mine_work.place = place;
            out.push_str(
                "At work in this project from another dove or the `flock` command (you can't message these: tell the user \
                 if your changes would meet theirs):\n",
            );
            for task in distant.iter().take(NEIGHBORS_SHOWN) {
                out.push_str(&task_line("a task", task.agents, &task.work, &mine_work));
            }
        }
        if !others.is_empty() {
            out.push_str(&format!("Other Flock sessions (message their root by name): {}.\n", others.join(", ")));
        }
        if !teammates.is_empty() {
            out.push_str(
                "Teammates (Live Share: agents on your teammates' doves, in the same repository; `message` or \
                 `ask_agent` them as @<handle>/<name>, or @<handle> for their lead):\n",
            );
            for (name, role, remote) in teammates {
                let what = if remote.lead { "lead".to_owned() } else { role.to_string() };
                out.push_str(&format!("- @{name} — {}'s {what}, {}", remote.owner, remote.status));
                out.push_str(&doing(remote.task.as_deref(), remote.activity.as_deref(), &remote.files));
                out.push('\n');
            }
        }
        Ok(out)
    }

    /// The system prompt block: who the agent is in the run and how to use
    /// the coordination tools. Built on first use (by then a batch's
    /// workers have all joined) and never changed after; what changes
    /// later reaches the agent in briefings and `agents`.
    pub fn prompt_block(&self) -> String {
        self.prompt.get_or_init(|| self.build_prompt_block(None)).clone()
    }

    /// A revived agent's block names the peers it first started with
    /// (`peers`, as saved) instead of today's, so that its system prompt is
    /// the one it ran with and the provider's cache still holds its
    /// transcript.
    pub fn revive_prompt_block(&self, peers: &str) {
        let _ = self.prompt.set(self.build_prompt_block(Some(peers)));
    }

    fn build_prompt_block(&self, saved_peers: Option<&str>) -> String {
        let mut st = self.hub.lock();
        // From here on it is told who joins and who finishes.
        let live = st.peers(self.key).iter().map(|key| st.seats[key].name.clone()).collect();
        if let Some(seat) = st.seats.get_mut(&self.key).filter(|seat| seat.parent.is_some()) {
            seat.peers = Some(live);
        }
        let Ok((me, run)) = st.run_of(self.key) else { return String::new() };
        let who = if run.talk.is_some() { "the agents you can message" } else { "everyone" };
        let brief = format!(
            "\n- What {who} must know goes in the team's brief: `message` `#brief` with `topic: fact` when you learn a rule \
             from the user, settle an interface or a decision, or find the path others will need. Agents at work read it at \
             their next step and later ones start with it, so don't repeat it to each; a topic's newer entry replaces the \
             older one."
        );
        let finished = match run.talk {
            Some(_) => "messages to it fail after that",
            None => "messages to it fail after that, but `ask_agent` still brings it back to answer a question",
        };
        let Some(parent) = me.parent else {
            return format!(
                "You are @{name}, the lead of this Flock run: the user talks to you, and the agents you start report to \
                 you.\n\
                 - Their messages arrive as a `<flock-briefing>` between your steps; `inbox` has them in full. An agent \
                 that asked you with `ask_agent` can't go on until you `answer`: put its question ahead of your own work.\n\
                 - `message` reaches an agent by name, a role (`@worker`), your children (`@children`) or everyone \
                 (`@all`). `agents` shows what each is doing, the files it changed and its board item: look there instead of \
                 asking for a status.\n\
                 - The board (`task_add`) is for work not assigned one-to-one: a queue several agents `task_claim` \
                 from, or items found along the way.\n\
                 - An agent leaves the run when it yields, and {finished}; to give it more work, `resume` it with \
                 `task`.{brief}",
                name = self.name
            );
        };
        let parent_name = st.seat(parent).map_or_else(|| "?".to_owned(), |seat| seat.name.to_string());
        let peers = match saved_peers {
            Some(peers) => peers.to_owned(),
            None => {
                let peers: Vec<String> = st.peers(self.key).iter().map(|key| format!("@{}", st.seats[key].name)).collect();
                let peers = if peers.is_empty() { "nobody yet".to_owned() } else { peers.join(", ") };
                // Kept for a revival (`revive_prompt_block`).
                if let Err(error) = run.store.agent_prompt_part(&run.session, &self.name, "peers", &peers) {
                    log::warn!("flock: can't save @{}'s peers: {error:#}", self.name);
                }
                peers
            }
        };
        format!(
            "You are @{name} ({role}) in a Flock run, started by @{parent_name}. Peers when you joined: {peers}. \
             You are told when one joins or finishes; `agents` shows what each is doing and the files it changed.\n\
             - Messages reach you as a `<flock-briefing>` between your steps; `inbox` has them in full, and `ack` \
             confirms one that asks for it. An agent that asked you with `ask_agent` can't go on until you \
             `answer`: put its question ahead of your own work.\n\
             - `message` reaches an agent by name, your parent (`@parent`), a role (`@reviewer`) or everyone \
             (`@all`); `reply_to` keeps a thread. Settle shared details (an interface, who edits which file) with \
             the agent concerned instead of guessing, and keep @{parent_name} for decisions only it can make. If a message \
             is refused, the agent is out of your reach in this flow; the refusal names who you can reach.\n\
             - On the board you hold one item at a time: `task_claim` it before you start, then `task_done`, or \
             `task_release` if you stop; `handoff` passes it on to another agent with a summary.\n\
             - When you `yield` you leave the run: messages to you fail, and agents you started are stopped. Collect \
             them with `wait_agents` first.{brief}",
            name = self.name,
            role = me.role,
        )
    }
}

/// The saved transcript of `agent`, a Flock agent of the session
/// `session` (empty when it never ran), oldest entry first.
pub(crate) fn saved_transcript(sessions: Arc<SessionStore>, session: &str, agent: &str) -> anyhow::Result<Vec<Entry>> {
    let store = Store::sessions(sessions)?;
    let name = store.saved_agents(session)?.into_iter().find(|saved| same_name(&saved.name, agent)).map(|saved| saved.name);
    Ok(parse_entries(&store.entries(session, name.as_deref().unwrap_or(agent))?))
}

/// Saved transcript rows as entries; unreadable ones are skipped.
/// A saved transcript's usage, summed over its replies, and the time from
/// its first entry to its last (`None` with fewer than two).
fn spent_of(entries: &[Entry]) -> (dove_agent_model::Usage, Option<u64>) {
    let mut usage = dove_agent_model::Usage::default();
    for entry in entries {
        if let EntryBody::Message { message: Message::Assistant(reply) } = &entry.body {
            usage.input_tokens += reply.usage.input + reply.usage.cache_write;
            usage.output_tokens += reply.usage.output;
            usage.cache_read_tokens += reply.usage.cache_read;
            *usage.cost_usd.get_or_insert(0.) += reply.usage.cost.total;
        }
    }
    let ran = match (entries.iter().map(|entry| entry.created_at).min(), entries.iter().map(|entry| entry.created_at).max()) {
        (Some(first), Some(last)) if entries.len() > 1 => u64::try_from(last - first).ok(),
        _ => None,
    };
    (usage, ran)
}

fn parse_entries(rows: &[String]) -> Vec<Entry> {
    rows.iter().filter_map(|row| crate::session::store::worker_entry(row)).collect()
}

fn briefing_line_ex(row: &Stored, inline_results: bool) -> (String, bool) {
    let body = excerpt(&row.body, BRIEFING_ITEM_CHARS);
    let thread = row.reply_to.map(|parent| format!(" (reply to #{parent})")).unwrap_or_default();
    let place = if row.is_channel() { format!(" in {}", row.conversation) } else { String::new() };
    let ack = if row.requires_ack { format!(" [ack requested: `ack` {}]", row.id) } else { String::new() };
    match row.kind {
        MessageKind::Question => {
            (format!("- Question #{} from @{}: they wait for your `answer` (question_id {}): {body}\n", row.id, row.from, row.id), false)
        }
        MessageKind::Answer => (format!("- Answer #{} from @{}{thread}: {body}\n", row.id, row.from), false),
        MessageKind::Handoff => (format!("- Handoff #{} from @{}{ack}: {body}\n", row.id, row.from), false),
        MessageKind::Message => (format!("- Message #{} from @{}{place}{thread}{ack}: {body}\n", row.id, row.from), false),
        MessageKind::Result => {
            if inline_results && row.body.len() <= RESULT_INLINE_BRIEFING_CHARS {
                (format!("- Result #{} from @{}: {}\n{}\n", row.id, row.from, result_summary(&row.body), row.body.trim()), true)
            } else {
                (
                    format!(
                        "- Result #{} from @{}: {}. Its full report: `wait_agents` or `inbox`.\n",
                        row.id,
                        row.from,
                        result_summary(&row.body)
                    ),
                    false,
                )
            }
        }
    }
}

/// `done: <the report's opening>` from a result envelope (including ground-truth `files="…"` when present).
fn result_summary(envelope: &str) -> String {
    let status = envelope.split("status=\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or("finished");
    let files = envelope
        .split("files=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .filter(|f| !f.is_empty())
        .map(|f| format!(" [files: {f}]"))
        .unwrap_or_default();
    let output = envelope.split_once("<output>").map_or(envelope, |(_, rest)| rest.split("</output>").next().unwrap_or(rest));
    let rule = if status == "declined" { " (the user's to decide: don't start it again)" } else { "" };
    format!("{status}{rule}{files}: {}", excerpt(output, RESULT_SUMMARY_CHARS))
}

/// The brief a resumed session's team had recorded.
fn saved_brief(store: &Store, session: &str) -> super::mailbox_policy::ContractLedger {
    use super::mailbox_policy::{ContractLedger, MailIntent, brief_topic};
    let mut ledger = ContractLedger::default();
    let rows = store.brief(session).unwrap_or_else(|error| {
        log::warn!("flock: can't read the team's brief: {error:#}");
        Vec::new()
    });
    for row in rows {
        if let Err(error) = ledger.post(row.from, MailIntent::Contract, brief_topic(&row.body), &row.body) {
            log::debug!("flock: left out of the brief: {error}");
        }
    }
    ledger
}

/// What an agent or a task is doing, after its name in a roster.
fn doing(task: Option<&str>, activity: Option<&str>, files: &[String]) -> String {
    let mut text = String::new();
    if let Some(task) = task {
        text.push_str(&format!(" — task: \"{}\"", clip(task, 160)));
    }
    if let Some(activity) = activity {
        text.push_str(&format!("; now: {}", clip(activity, 80)));
    }
    if !files.is_empty() {
        text.push_str(&format!("; changed: {}", few(files)));
    }
    text
}

/// `who`, the lead of another task with `agents` of its own, and what that
/// task is doing (`theirs`), as one that does `mine` reads of it.
fn task_line(who: &str, agents: usize, theirs: &Work, mine: &Work) -> String {
    let mut line = format!("- {who}");
    if agents > 0 {
        line.push_str(&format!(", {agents} agent{} running", if agents == 1 { "" } else { "s" }));
    }
    line.push_str(&theirs.elsewhere(mine));
    let given = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    line.push_str(&doing(given(&theirs.ask).as_deref(), given(&theirs.now).as_deref(), &theirs.files()));
    line.push('\n');
    line
}

/// ` ("<ask>")`: what the user asked of a task, when that is known.
fn asked_of(ask: &str) -> String {
    if ask.is_empty() { String::new() } else { format!(" (\"{}\")", clip(ask, 160)) }
}

/// The first of `files`, and how many more there are.
fn few(files: &[String]) -> String {
    let shown = &files[..files.len().min(FILES_SHOWN)];
    let more = files.len() - shown.len();
    let more = if more > 0 { format!(" +{more} more") } else { String::new() };
    format!("{}{more}", shown.join(", "))
}

/// For run `told`: the task `about` changed `files`, which it changed too.
fn overlap_note(st: &State, told: u64, about: u64, files: &[PathBuf]) -> Option<String> {
    let (lead, about_run) = (st.seats.get(&about)?, st.runs.get(&about)?);
    let mine = &st.runs.get(&told)?.work;
    let files: Vec<String> = files.iter().map(|file| mine.shown(file)).collect();
    let about_text = asked_of(&about_run.work.ask);
    if about_run.conductor {
        return Some(format!(
            "Another task (a conductor flow){about_text} in this project and yours both changed {}. Read the current text before \
             editing there again and keep what that task wrote; tell the user if the changes don't fit together.",
            few(&files)
        ));
    }
    Some(format!(
        "@{}, another task in this project{about_text}, and yours both changed {}. Read the current text before editing there \
         again, keep what that task wrote, and `message` @{} if the changes don't fit together.",
        lead.name,
        few(&files),
        lead.name
    ))
}

/// `text` on one line, at most `max` chars, `…` when cut.
fn clip(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// `text` on one line, at most `max` bytes (on a char boundary), marked
/// when cut.
fn excerpt(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.as_str();
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… (cut; `inbox` has the rest)", &text[..end])
}

/// Tool calls a crash cut off get a result saying so: providers refuse a
/// call without one.
fn close_open_calls(entries: &mut Vec<Entry>) {
    let answered: Vec<String> = entries
        .iter()
        .filter_map(|entry| match &entry.body {
            EntryBody::Message { message: Message::ToolResult(result) } => Some(result.tool_call_id.clone()),
            _ => None,
        })
        .collect();
    let open: Vec<(String, String)> = entries
        .iter()
        .filter_map(|entry| match &entry.body {
            EntryBody::Message { message: Message::Assistant(assistant) } => Some(assistant),
            _ => None,
        })
        .flat_map(|assistant| &assistant.content)
        .filter_map(|content| match content {
            Content::ToolCall { id, name, .. } if !answered.contains(id) => Some((id.clone(), name.clone())),
            _ => None,
        })
        .collect();
    for (id, name) in open {
        let seq = entries.last().map_or(0, |last| last.seq + 1);
        let result = ToolResultMessage {
            tool_call_id: id,
            tool_name: name,
            content: vec![Content::Text { text: "Interrupted: dove stopped before this call finished.".into(), text_signature: None }],
            is_error: true,
            timestamp: now_ms(),
        };
        entries.push(Entry {
            id: uuid::Uuid::now_v7().to_string().into(),
            parent_id: entries.last().map(|last| last.id.clone()),
            seq,
            created_at: now_ms(),
            body: EntryBody::Message { message: Message::ToolResult(result) },
        });
    }
}

fn db_error(error: anyhow::Error) -> String {
    format!("The Flock database failed: {error:#}")
}

#[cfg(test)]
#[path = "bus_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "bus_scenarios.rs"]
mod scenarios;
