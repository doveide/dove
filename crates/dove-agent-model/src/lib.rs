//! The session model of Flock, dove's own agent.
//!
//! The runtime (`dove-agent`) emits these types and dove's UI renders them.
//! The runtime runs on its own threads and talks to the UI only through a
//! [`Session`]: commands go in with [`Session::send`], updates come out of
//! [`Session::events`]. Nothing here depends on GPUI.

use std::{path::PathBuf, sync::Arc, time::Duration};

use serde::Serialize;

mod card;
mod flow;
mod guards;
mod tools;

pub use card::{
    BuildCard, BuildJob, BuildState, CardDiagnostic, DebugCard, DebugState, EditCard, EditCardFile, EditHunk, Frame, Local, LspCard,
    McpArgument, McpCard, McpHit, Place, Reference, RenamedFile, ServiceCard, ServiceState, Severity, SourceLine, TestFailure, ToolCard,
    WebCard, WebSource,
};
pub use flow::{BudgetState, ChosenBy, FlowChoice, FlowEvent, NodePath, NodeState, Pulse, RunId, RunOutcome, TriggerPayload};
pub use guards::{
    AlsoFired, CorrectionKind, Detector, DroppedPartial, GUARD_CHANGE, GUARD_CONTINUE, GUARD_STOP, GuardAnswer, GuardFiring, GuardId,
    GuardKind, GuardOrigin, GuardPauseMode, GuardProblem, GuardResponse, GuardSource, GuardStats, GuardStream, GuardSuggestion,
    GuardTrigger, SuggestionStatus,
};
pub use tools::{GATEWAY, first_line, gateway_call, is_internal_url, str_arg, tool_kind, tool_title};

/// Identifier of a transcript item, unique within one session.
pub type ItemId = Arc<str>;

/// What dove knows about Flock before starting it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentInfo {
    pub name: Arc<str>,
    pub description: Arc<str>,
    pub version: Option<Arc<str>>,
    pub install: InstallState,
    /// `Some(true)` with a credential or a local model, `Some(false)` with
    /// none, `None` when dove can't tell.
    pub signed_in: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallState {
    /// Ready to start.
    Installed,
    /// Can't be started yet: no credential, or the runtime failed to open.
    Unavailable(Arc<str>),
}

/// Where the session is in its life.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Status {
    Starting,
    Idle,
    Working,
    /// Waiting on the user: an approval or a question.
    NeedsYou,
    /// The last turn finished.
    Done,
    /// dove closed (or crashed) while it worked: its work stopped where it
    /// was and [`Command::Resume`] takes it up again. Not a failure. A
    /// session is interrupted when its own turn was cut off, or agents it
    /// had started were.
    Interrupted,
    Failed(Arc<str>),
    Exited,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// Running cost of the session in USD, when the agent reports it.
    pub cost_usd: Option<f64>,
    /// Fraction of the context window in use, 0..=1.
    pub context_used: Option<f32>,
    /// Tokens in the context now (the last request's prompt).
    pub context_tokens: Option<u64>,
    /// The model's context window, in tokens.
    pub context_window: Option<u64>,
    /// What the context is made of, when the runtime can tell.
    pub context_breakdown: Option<ContextBreakdown>,
    /// The fraction of the window (0..=1) at which the session compacts
    /// itself, when it does.
    pub compact_at: Option<f32>,
}

/// Estimated tokens per part of the context.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ContextBreakdown {
    /// The system prompt and tool definitions.
    pub system: u64,
    /// Messages, thinking and tool calls and results other than files.
    pub conversation: u64,
    /// Tool results of `read` and `grep`.
    pub files: u64,
}

/// A file the user attached to a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub path: PathBuf,
    pub mime: Arc<str>,
    pub kind: AttachmentKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum AttachmentKind {
    Image,
    File,
}

impl Attachment {
    /// An attachment of `path`, its mime type guessed from the extension.
    pub fn from_path(path: impl Into<PathBuf>) -> Attachment {
        let path = path.into();
        let extension = path.extension().and_then(|extension| extension.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
        let mime = mime_for_extension(&extension);
        let kind = if mime.starts_with("image/") { AttachmentKind::Image } else { AttachmentKind::File };
        Attachment { path, mime: mime.into(), kind }
    }

    pub fn is_image(&self) -> bool {
        self.kind == AttachmentKind::Image
    }
}

/// The mime type of a lowercase file extension; `application/octet-stream`
/// when unknown.
pub fn mime_for_extension(extension: &str) -> &'static str {
    match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "txt" | "log" | "rs" | "toml" | "yaml" | "yml" | "js" | "ts" | "tsx" | "jsx" | "py" | "go" | "c" | "h" | "cpp" | "hpp" | "cc"
        | "java" | "kt" | "swift" | "rb" | "sh" | "ps1" | "lua" | "sql" | "ini" | "cfg" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Where an [`Item::Image`] came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ImageSource {
    /// A screenshot of dove taken by a host tool.
    Screenshot,
    /// An image file the agent showed (`show_image`).
    File,
    /// An image a tool generated.
    Generated,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelInfo {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub provider: Option<Arc<str>>,
}

/// How hard the session's agent thinks.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EffortInfo {
    /// What its requests go out with (`"low"`, `"high"`); `None`: off.
    pub level: Option<Arc<str>>,
    /// Set to Auto: it starts low and goes to high once the task proves hard.
    pub auto: bool,
    /// Why Auto went to high, once it did.
    pub escalated: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Item {
    User {
        id: ItemId,
        text: String,
        attachments: Vec<Attachment>,
    },
    /// Markdown; grows while streaming.
    Assistant {
        id: ItemId,
        text: String,
    },
    Thinking {
        id: ItemId,
        text: String,
    },
    Tool(ToolCall),
    Plan {
        id: ItemId,
        entries: Vec<PlanEntry>,
    },
    Notice {
        id: ItemId,
        level: NoticeLevel,
        text: String,
    },
    /// An image shown in the chat: a screenshot, a file the agent showed, or
    /// a generated image. `width`/`height` are its pixel size.
    Image {
        id: ItemId,
        path: PathBuf,
        caption: Option<String>,
        width: u32,
        height: u32,
        source: ImageSource,
    },
}

impl Item {
    pub fn id(&self) -> &ItemId {
        match self {
            Item::User { id, .. }
            | Item::Assistant { id, .. }
            | Item::Thinking { id, .. }
            | Item::Plan { id, .. }
            | Item::Notice { id, .. }
            | Item::Image { id, .. } => id,
            Item::Tool(call) => &call.id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ToolCall {
    pub id: ItemId,
    pub kind: ToolKind,
    /// Short human title, e.g. `"Edit src/main.rs"` or `"cargo test"`.
    pub title: String,
    pub status: ToolStatus,
    /// Output so far (command output, search hits, fetched text), plain text.
    pub output: String,
    pub locations: Vec<PathBuf>,
    pub diff: Option<Diff>,
    pub duration: Option<Duration>,
    /// What the debug, service, build, lsp and web tools found, for the
    /// chat's tool cards (the UI's; the model reads `output`).
    pub card: Option<ToolCard>,
    /// The arguments it ran with (after a gateway call is unwrapped), for
    /// the chat's detail of the step; `None` in sessions saved before they
    /// were kept, and for calls without arguments.
    pub input: Option<serde_json::Value>,
    /// How a command ended; `None` for other tools and while it runs.
    pub exit: Option<Exit>,
}

/// How a command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Exit {
    /// It exited with this code.
    Code(i32),
    /// A signal killed it.
    Signal(i32),
    /// It ran past its timeout and was killed.
    Timeout,
    /// The turn was stopped while it ran.
    Aborted,
    /// It stopped to wait on input nobody would give, and was killed.
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Fetch,
    Think,
    /// A subagent / task spawn.
    Task,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Diff {
    pub path: PathBuf,
    /// `None` for a new file.
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PlanEntry {
    pub text: String,
    pub status: PlanStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Done,
}

/// A question the agent is blocked on.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Approval {
    pub id: Arc<str>,
    pub title: String,
    pub detail: Option<String>,
    /// The tool call this approval is about, when there is one.
    pub tool: Option<ItemId>,
    pub options: Vec<ApprovalOption>,
    /// What the call asking permission would do, for its card; `None` for
    /// a question, a guard's pause or a budget's offer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<Box<PermissionRequest>>,
    /// When an unattended approval (a guard's pause) continues on its own, as
    /// Unix milliseconds; `None` when it waits indefinitely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// A call asking permission, read for its card: the kind of action, what
/// it names, why (the agent's own words), and what it would change.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PermissionRequest {
    pub kind: RequestKind,
    /// The command line, `GET <url>`, the path or the tool it names.
    pub subject: String,
    /// Why, in the agent's own words: what it wrote just before the call.
    pub why: Option<String>,
    /// What it would do, one line each.
    pub facts: Vec<RequestFact>,
    /// The lines an edit adds (`+ `) and removes (`- `).
    pub diff: Vec<String>,
    /// The files a delete removes, as the project names them.
    pub files: Vec<String>,
    /// What a push sends.
    pub push: Option<PushInfo>,
    /// The same command made safer, which the user may allow instead (an
    /// install without its scripts).
    pub safer: Option<String>,
    /// The name of the project the call works in ("dove").
    pub project: Option<String>,
    /// The MCP server whose tool it would use, as people name it
    /// ("GitHub").
    pub server: Option<String>,
}

/// The kinds of action a permission card tells apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum RequestKind {
    #[default]
    Other,
    Run,
    /// A command that installs packages (runs code from the internet).
    Install,
    Edit,
    /// An edit to a file outside the project.
    EditOutside,
    Delete,
    Internet,
    /// A push or publish.
    Push,
    Mcp,
    /// Driving the mouse and keyboard.
    Computer,
}

/// One thing a call would do, and the mark it is shown with.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RequestFact {
    pub mark: FactMark,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum FactMark {
    Check,
    Clock,
    Offline,
    Online,
    Lock,
    Warn,
    Download,
    Undo,
    Eye,
    /// Acts outside dove (an MCP tool that changes things).
    Outside,
    /// Uses a login of yours.
    Key,
}

/// What a push sends: `feat/x → origin`, `3 commits · 4 files · +38 −11`,
/// and the pull request it opens.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PushInfo {
    pub target: String,
    pub stats: Option<String>,
    pub pull_request: Option<String>,
}

impl Approval {
    /// What the id of an `ask` question starts with: a question the agent
    /// put to the user, as told from the approval of a call, a guard's
    /// pause or a budget's offer, which offer choices too.
    pub const ASK_ID: &str = "ask-";

    /// Whether `id` is an `ask` question's.
    pub fn is_ask(id: &str) -> bool {
        id.starts_with(Self::ASK_ID)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ApprovalOption {
    pub id: Arc<str>,
    pub label: String,
    pub kind: ApprovalKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ApprovalKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    /// Free choice (e.g. an `ask` dialog option).
    Choice,
    /// An option of an `ask` question that takes several: the user ticks
    /// any number of them and sends them together ([`ask_reply`]). A view
    /// that can't tick may send one alone, like a [`Self::Choice`].
    Pick,
    /// The user writes their own answer (an `ask` question's "Other…"):
    /// the view opens a field and sends the text with [`ask_reply`]. A view
    /// without a field leaves this option out.
    Typed,
}

/// The `option` of a [`Command::Respond`] that answers an `ask` question:
/// the ids of the options taken, joined by `,`, then, when the user wrote
/// an answer of their own, a line break and the text. One option id alone
/// is the plain choice every view can send.
pub fn ask_reply(picked: &[&str], typed: Option<&str>) -> Arc<str> {
    let mut reply = picked.join(",");
    if let Some(text) = typed.map(str::trim).filter(|text| !text.is_empty()) {
        reply.push('\n');
        reply.push_str(text);
    }
    reply.into()
}

/// An [`ask_reply`] read back: the option ids taken and the written text.
pub fn parse_ask_reply(reply: &str) -> (Vec<&str>, Option<&str>) {
    let (ids, typed) = match reply.split_once('\n') {
        Some((ids, text)) => (ids, Some(text.trim()).filter(|text| !text.is_empty())),
        None => (reply, None),
    };
    (ids.split(',').map(str::trim).filter(|id| !id.is_empty()).collect(), typed)
}

/// A child agent spawned by the session (a Flock worker).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Subagent {
    pub id: Arc<str>,
    pub name: String,
    pub task: String,
    pub status: Status,
    pub usage: Usage,
    /// The model role it was spawned for (`smol`, `task`, `slow`, ...),
    /// when one picked its model.
    pub role: Option<Arc<str>>,
    /// The model it runs on, `provider/id`, once resolved.
    pub model: Option<Arc<str>>,
    /// What it is doing now (the title of its latest tool call).
    pub activity: Option<String>,
    /// The parent agent's name; `None` for the lead's direct children.
    pub parent: Option<Arc<str>>,
    /// The agent definition it runs (`worker`, `runner`, `reviewer`, or a
    /// custom one); `None` outside Flock.
    pub agent: Option<Arc<str>>,
    /// The flow node it is a copy of (`worker`, `n5`, `swarm/inner`), once
    /// the runtime runs flows.
    pub node: Option<NodePath>,
    /// It works in a copy of the project of its own (isolation), not in
    /// the lead's tree.
    pub isolated: bool,
    /// How long it had run, in ms, when a resumed session listed it again
    /// from its saved run; `None` for one this session started.
    pub ran_ms: Option<u64>,
}

/// What a Flock agent-to-agent message is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// A direct message or a channel post.
    Message,
    /// `ask_agent`: the sender is blocked until it is answered.
    Question,
    /// `answer` to a question (`reply_to` is the question).
    Answer,
    /// `handoff`: a task and a context summary passed to the recipient.
    Handoff,
    /// A worker finished: its yielded result (or error), to its parent.
    Result,
}

/// Where a task of a Flock run's shared board is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Open,
    Claimed,
    Done,
    Dropped,
}

/// One task of a Flock run's shared board.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BoardTask {
    /// `T-3`.
    pub id: Arc<str>,
    pub title: String,
    pub detail: Option<String>,
    pub status: TaskState,
    /// The agent holding it (claimed), or that finished it (done).
    pub claimed_by: Option<Arc<str>>,
    /// The latest done / release / handoff note.
    pub note: Option<String>,
}

/// UI → runtime.
#[derive(Clone, Debug)]
pub enum Command {
    /// A new message. Sent while a turn runs, it is queued and runs as a
    /// follow-up after the turn, never interrupting it.
    Prompt {
        text: String,
        attachments: Vec<Attachment>,
    },
    /// Redirect a running turn, delivered at the next step boundary. Idle,
    /// it is a prompt.
    Steer {
        text: String,
        attachments: Vec<Attachment>,
    },
    /// Compact the context now.
    Compact,
    Cancel,
    Respond {
        approval: Arc<str>,
        option: Arc<str>,
    },
    SetModel {
        model: Arc<str>,
    },
    /// Rewind to just before the `user_index`th user message of the session
    /// (0-based, counting every [`Item::User`] in the transcript, sent by dove
    /// or replayed), dropping it and everything after it from the agent's
    /// context. Answered by [`Event::Rewound`], or by a warning
    /// [`Item::Notice`] when the agent can't (no rewind, cancelled, unknown).
    /// `files_undone`: the user put back the files the dropped part changed;
    /// otherwise the agent is told they stay as that part left them.
    Rewind {
        user_index: usize,
        files_undone: bool,
    },
    /// Set the reasoning effort by name (`"low"`, `"high"`, ...); `None`
    /// turns thinking off.
    SetThinking {
        level: Option<Arc<str>>,
    },
    /// Whether messages from other agents may wake the session when it is
    /// idle (on by default).
    SetWake {
        wake: bool,
    },
    /// How the session's agents ask before acting, for this session only
    /// (`approvals.mode`'s names: `ask`, `write`, `yolo`); `None` follows
    /// the config again. Every agent of the session decides by it from its
    /// next call, and the session keeps it: resumed, it runs on it again
    /// ([`Event::ApprovalMode`]).
    SetApprovalMode {
        mode: Option<Arc<str>>,
    },
    /// The user answers a Flock agent's question to the lead (an
    /// `ask_agent`, `question` being its `AgentMessage` id), as the lead;
    /// the asker unblocks. The bus carries text: each attachment goes as
    /// a path mention the agent opens with `read` (images too).
    Answer {
        question: Arc<str>,
        text: String,
        attachments: Vec<Attachment>,
    },
    /// The user writes to a Flock agent (`to`: its name, or a `#channel`)
    /// as the lead; it reads it at its next step, or wakes for it.
    /// Attachments go as for [`Command::Answer`].
    Message {
        to: Arc<str>,
        text: String,
        attachments: Vec<Attachment>,
    },
    /// The user stops Flock worker `name`'s turn (Stop while it drove the
    /// computer): it ends at once, and the result its lead reads is
    /// `reason`. Like any stopped agent it can be resumed later.
    StopWorker {
        name: Arc<str>,
        reason: String,
    },
    /// The user stops one running tool call (Stop under a running command):
    /// item `item` of agent `agent` (a Flock worker's name, `None` for the
    /// session's own agent). What it started is killed, its result says
    /// the user stopped it, and the turn goes on.
    StopCall {
        agent: Option<Arc<str>>,
        item: ItemId,
    },
    /// Pause (`held`) or resume Flock agent `agent`, or every agent of the
    /// session, the lead too (`None`). A paused agent stops before its next
    /// request to the model (a tool already running finishes) and waits
    /// there with its context as it was; resumed, it goes on from there.
    /// Resuming every agent resumes those paused one by one too, but never
    /// what the spending limit holds ([`Command::HoldForBudget`]).
    Hold {
        agent: Option<Arc<str>>,
        held: bool,
    },
    /// Hold (`held`) or let go every agent of the session for the spending
    /// limit, as [`Command::Hold`] does for the user, and apart from it: an
    /// agent waits while either holds it.
    HoldForBudget {
        held: bool,
    },
    /// Run the session on another flow from its next prompt; the chat keeps
    /// its history. Queued and installed once the turn settles when a turn
    /// or flow run is active.
    SetFlow {
        flow: FlowChoice,
    },
    /// A non-prompt trigger fired (`trigger`: its node): the session runs the
    /// flow from it.
    Fire {
        trigger: NodePath,
        payload: TriggerPayload,
    },
    /// The user's answer to a paused run (or a change while it runs): its
    /// budget becomes `limit_usd` (`None`: no limit) and paused agents go on.
    SetRunBudget {
        run: RunId,
        limit_usd: Option<f64>,
    },
    /// The user's answer to a guard's pause ([`GuardFiring::pause`] is the
    /// approval id). `Respond` with a `guard-*` option works too.
    GuardAnswer {
        approval: Arc<str>,
        answer: GuardAnswer,
    },
    /// Take up what dove's closing cut off ([`Status::Interrupted`]): the
    /// agents that were running go on from their saved transcripts, and so
    /// does the session's own turn. One command for the session and every
    /// agent under it; ignored when nothing was interrupted.
    Resume,
    /// Graduate an unpromoted `/btw` side thread into a standalone task in
    /// place, without stopping its running turn, services, or subagents:
    /// detaches its root tether, re-enables idle keep-warm and memory
    /// consolidation, and restores any parent plan card it skipped while
    /// unpromoted.
    PromoteSideThread,
    /// The session ends. After [`Command::Cancel`] it was ended on purpose;
    /// on its own (dropping the [`Session`] sends it too) dove is going
    /// away, and what was running reopens as [`Status::Interrupted`].
    Close,
}

/// Runtime → UI. Items are keyed by id: `ItemAdded` once, then
/// `TextDelta`/`ItemUpdated` for the same id.
#[derive(Clone, Debug, Serialize)]
pub enum Event {
    Status(Status),
    /// The agent's own turn ended while agents it started still run: it
    /// holds for their results (`true`; its status stays `Working`, the
    /// work goes on) and takes the user's next message at once. `false`
    /// once the hold is over: a new turn started, or the last agent ended.
    Held(bool),
    ItemAdded(Item),
    /// Append to the text of an `Assistant`/`Thinking` item (streaming).
    TextDelta {
        id: ItemId,
        delta: String,
    },
    /// Replace an item (tool progress, plan changes, final text).
    ItemUpdated(Item),
    ApprovalRequested(Approval),
    ApprovalResolved {
        id: Arc<str>,
    },
    Usage(Usage),
    Models {
        current: Option<Arc<str>>,
        available: Vec<ModelInfo>,
    },
    /// The session's effort, at start and when it changes (an Auto
    /// session going to high).
    Effort(EffortInfo),
    Subagents(Vec<Subagent>),
    Title(String),
    /// The agent rewound to just before the `user_index`th user message: the
    /// UI drops that user item and everything after it, and puts `text` (the
    /// message) back in the composer.
    Rewound {
        user_index: usize,
        text: String,
    },
    /// The loop has a user message it does not run now; a UI that showed
    /// the message as on its way says what became of it.
    Deferred(Deferred),
    /// Flock agents talking: a direct message, a channel post,
    /// a question, an answer or a handoff. `to` is the channel (`#flock`) or
    /// the recipients' names joined by `, `; `at` is Unix ms.
    AgentMessage {
        id: Arc<str>,
        from: Arc<str>,
        to: Arc<str>,
        body: String,
        at: i64,
        kind: MessageKind,
        reply_to: Option<Arc<str>>,
    },
    /// The run's shared task board after a change.
    TaskBoard {
        tasks: Vec<BoardTask>,
    },
    /// A Flock worker's file change: its `edit`/`write`/
    /// `delete`/`move` tool call, on every status update, with the diff.
    /// `agent` is the worker's name. `held`: made in the worker's own copy
    /// of the project and kept there for the user's review (`merge:
    /// "review"`), so not in the lead's tree until the user merges it.
    WorkerTool {
        agent: Arc<str>,
        call: ToolCall,
        held: bool,
    },
    /// An isolated Flock worker finished and its change did not reach the
    /// lead's tree (held for review, a conflict, unfinished, a failed
    /// merge): none of its edits are in the tree.
    WorkerUnmerged {
        agent: Arc<str>,
    },
    /// One event of a Flock worker's own transcript, for
    /// watching it: its `ItemAdded`, `ItemUpdated`, `TextDelta`, `Status`,
    /// `Usage` and `ApprovalRequested`/`ApprovalResolved`. `agent` is the
    /// worker's unique name (its `Subagent::id`/`name`); item ids are
    /// unique within that worker. Nested workers are reported the same way.
    Worker {
        agent: Arc<str>,
        event: Box<Event>,
    },
    /// The id of the session in dove's session store, once it
    /// exists: at start for a resumed session, else when the first message
    /// is saved. What `StartOptions::resume` and `worker_transcript` take.
    SessionId(Arc<str>),
    /// Metadata for a `/btw` forked side thread, emitted on start/resume.
    SideThread(SideThread),
    /// A resumed session's own approval mode (`yolo`, `write`, `ask`), as
    /// it was kept with it, sent at start: the session already runs on it.
    /// `None`: it kept none and follows the config.
    ApprovalMode(Option<Arc<str>>),
    /// When items of a resumed session's replayed transcript happened
    /// (their ids, Unix ms), sent after them: their ages
    /// read from then, not from the replay.
    ItemTimes(Vec<(ItemId, i64)>),
    /// Context compaction progress.
    Compaction(CompactionEvent),
    /// A Flock flow run's live state.
    Flow(FlowEvent),
    /// A guard fired, or (same `id`) its pause was answered. A resumed
    /// session sends its saved firings after the replayed transcript.
    Guard(GuardFiring),
    /// Guard files that couldn't be used (bad frontmatter, a pattern that
    /// doesn't compile), at session start: they are skipped, the session
    /// runs.
    GuardProblems(Vec<GuardProblem>),
    /// A guard drafted from the user's correction (a denial with a reason,
    /// a discarded edit, "don't …"), validated and waiting for a click:
    /// it is never saved on its own.
    GuardSuggestion(GuardSuggestion),
    /// The session ended; no more events follow.
    Exited {
        code: Option<i32>,
        error: Option<String>,
    },
}

/// What the loop does with a user message it does not run now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Deferred {
    /// The turn ended, stopped or failed, before the loop took the messages
    /// that waited in it: the next `messages` [`Item::User`]s are those,
    /// kept in the conversation without running. The model reads them with
    /// the next turn.
    Unread { messages: usize },
    /// A message saying `text`, sent while a flow run goes that has no
    /// agent to steer now: it waits for the run to end and starts the next
    /// one (its [`Item::User`] comes then).
    NextRun { text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum CompactionEvent {
    /// Summarizing `turns` earlier turns.
    Started {
        turns: usize,
    },
    /// The notes are being written: `written` tokens of the `expected` a
    /// compaction's notes usually come to, condensing `messages` messages.
    /// Sent when the writing starts and as the notes stream in.
    Progress {
        messages: usize,
        written: u64,
        expected: u64,
    },
    /// Done: the context went from `before` to `after` tokens, the last
    /// `kept_turns` turns stayed verbatim and `summary` (markdown) replaced
    /// the rest.
    Done {
        before: u64,
        after: u64,
        kept_turns: usize,
        summary: String,
    },
    Failed {
        error: String,
    },
}

/// Metadata for a `/btw` forked side thread (retained as fork-boundary
/// provenance after promotion into a standalone task).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SideThread {
    /// Active 1-hop anchor to the root main task while this `/btw` thread is
    /// unpromoted; `None` once promoted into a standalone task (or if the root
    /// session was deleted).
    pub root_session_id: Option<Arc<str>>,
    /// Number of replayed transcript items copied from the parent before the
    /// fork boundary (collapsed behind the fork divider by default).
    pub forked_items: usize,
    /// Number of user and assistant messages in the inherited snapshot.
    pub forked_messages: usize,
    /// True once the side thread has been promoted into a standalone task.
    pub promoted: bool,
}

impl SideThread {
    /// Active 1-hop parent session id while this `/btw` thread is unpromoted;
    /// `None` once promoted into a standalone task (or if its root was deleted).
    pub fn active_root(&self) -> Option<&Arc<str>> {
        (!self.promoted).then_some(self.root_session_id.as_ref()).flatten()
    }
}

/// Options for starting a session.
#[derive(Clone, Debug)]
pub struct StartOptions {
    pub cwd: PathBuf,
    /// Model to select at start, by id, when the agent supports it.
    pub model: Option<Arc<str>>,
    /// Session to resume, by id in dove's session store.
    pub resume: Option<Arc<str>>,
    /// The flow to run; `None`: the project's (else the default, else the
    /// built-in). A resumed session runs the flow it saved.
    pub flow: Option<FlowChoice>,
}

/// A running session. Dropping it closes it.
pub struct Session {
    commands: smol::channel::Sender<Command>,
    events: smol::channel::Receiver<Event>,
}

impl Session {
    /// Used by the runtime: the pair its thread holds is the mirror image.
    pub fn new(commands: smol::channel::Sender<Command>, events: smol::channel::Receiver<Event>) -> Self {
        Self { commands, events }
    }

    /// Queue a command. Fails only once the session is gone.
    pub fn send(&self, command: Command) -> anyhow::Result<()> {
        self.commands.try_send(command).map_err(|_| anyhow::anyhow!("agent session has ended"))
    }

    /// Updates from the session, in order. Await `recv()` on an executor.
    pub fn events(&self) -> smol::channel::Receiver<Event> {
        self.events.clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.commands.try_send(Command::Close);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_guess_mime_and_kind_by_extension() {
        let png = Attachment::from_path("shots/A.PNG");
        assert_eq!(&*png.mime, "image/png");
        assert_eq!(png.kind, AttachmentKind::Image);
        let notes = Attachment::from_path("notes.md");
        assert_eq!(&*notes.mime, "text/markdown");
        assert_eq!(notes.kind, AttachmentKind::File);
        assert_eq!(&*Attachment::from_path("blob").mime, "application/octet-stream");
    }
}
