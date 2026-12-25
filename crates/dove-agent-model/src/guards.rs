//! Guards. A guard is a trigger (what
//! the agent writes, what it does, or a light model's verdict), a response
//! ladder (nudge, rewind, pause and ask) and the message it sends. The
//! runtime reports each firing as [`Event::Guard`](crate::Event::Guard);
//! a pause is an [`Approval`](crate::Approval) answered with
//! [`Command::GuardAnswer`](crate::Command::GuardAnswer).

use std::{path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::ItemId;

/// A guard's id, unique across its sources: `builtin/same-call`,
/// `deepseek/dropped-plan`, a file guard's file stem (`no-box-leak`).
pub type GuardId = Arc<str>;

/// What a guard watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardKind {
    /// Regex or ast-grep patterns over what the agent writes.
    Pattern,
    /// A detector over what the agent does (loops, failures, spend).
    Behaviour,
    /// A light model checks a candidate call against a plain-language rule,
    /// after the scope and pattern pre-filters pass.
    Judge,
}

/// One step of a guard's ladder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardResponse {
    /// The step finishes; the correction is attached to its tool result (or
    /// follows the response). Nothing is wasted, the prompt cache holds.
    Nudge,
    /// The stream is cut before the tool runs, the partial is dropped, and
    /// the step is retried with the correction as a suffix.
    Rewind,
    /// The step is held and the user is asked: Continue / Change approach /
    /// Stop.
    Pause,
}

/// What happens when a guard reaches its `Pause` rung.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardPauseMode {
    /// Wait for the configured timeout (30 s by default), then continue on its
    /// own if nobody answers.
    #[default]
    AutoContinue,
    /// Hold and wait indefinitely until the user answers.
    Wait,
    /// Never pause: downgrade `Pause` rungs to `Nudge` so the agent keeps
    /// running and still receives the guard's correction message.
    Nudge,
}

/// Where a guard came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardOrigin {
    /// A built-in pack (on by default).
    Builtin,
    /// `.dove/guards/*.md` in the project.
    Project,
    /// `%APPDATA%\dove\agent\guards\*.md`.
    Personal,
    /// Inline in a Flock flow (the flow, or one agent node).
    Flow,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardSource {
    pub origin: GuardOrigin,
    /// The pack of a built-in guard (`behaviour`, `deepseek`, `tool-text`).
    pub pack: Option<Arc<str>>,
    /// The file of a file guard.
    pub path: Option<PathBuf>,
}

/// Which stream a pattern matched in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardStream {
    Text,
    Thinking,
    /// A tool call's arguments (for `edit`/`write`, only what it introduces).
    Tool,
}

/// The behaviour detectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    /// The same tool call with the same arguments bringing the same result
    /// back, again and again.
    SameCall,
    /// The same command failing with the same error.
    SameFailure,
    /// A file edited back to a content it had (A→B→A).
    EditOscillation,
    /// The same range read again with no edit in between.
    Reread,
    /// Steps with no new file change and no new information.
    NoProgress,
    /// Spend per minute, or tokens per step, spiking.
    SpendVelocity,
    /// Tests deleted or skipped, assertions loosened.
    TestWeakening,
    /// Edits outside the agent's tree, or to generated/vendored files.
    OutOfScope,
    /// A tool call written as text instead of called.
    ToolCallAsText,
    /// A call to a tool that doesn't exist.
    UnknownTool,
    /// A plan left behind: an item `doing` for many steps while the edits
    /// went to files of later items, or of none (DeepSeek).
    DroppedPlan,
    /// An edit that would conflict with a teammate's change in a Live Share
    /// session (their version of the same or touching lines), before the
    /// agent coordinated with the teammate's agent.
    TeamOverlap,
}

/// What fired a guard.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuardTrigger {
    Pattern {
        stream: GuardStream,
        /// The matched text with a little context (untrusted).
        excerpt: String,
        /// The tool whose arguments matched, and the file they name.
        tool: Option<Arc<str>>,
        path: Option<PathBuf>,
    },
    Behaviour {
        detector: Detector,
        /// How many times it was seen (the "×3").
        count: u32,
        /// What was repeated: the command, the file, the spend.
        detail: String,
    },
    Judge {
        /// The judge model's reason.
        verdict: String,
        /// What asking cost (counted into the session's spend).
        cost_usd: f64,
    },
}

/// How the user answered a guard's pause.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "text", rename_all = "snake_case")]
pub enum GuardAnswer {
    /// Let the held step go on as it was.
    Continue,
    /// Drop the held step; the text is the user's direction.
    ChangeApproach(String),
    /// A message the user sent while it waited answered it: the correction
    /// says so and the message follows as itself.
    Message,
    /// End the turn.
    Stop,
}

/// What the stream had produced when a rewind dropped it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DroppedPartial {
    /// The transcript items it showed (text, thinking, tool calls); never
    /// run, never in the context. The UI greys or folds them.
    pub items: Vec<ItemId>,
    /// Output tokens thrown away (paid for).
    pub tokens: u64,
}

/// One firing of a guard. [`Event::Guard`](crate::Event::Guard) carries it
/// when it fires, and again (same `id`) when a pause is answered; a
/// resumed session replays its saved firings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuardFiring {
    /// Unique and stable (saved with the session, keys its stats).
    pub id: Arc<str>,
    pub guard: GuardId,
    /// Its display name.
    pub name: String,
    pub kind: GuardKind,
    pub source: GuardSource,
    pub trigger: GuardTrigger,
    /// One line for the chip: "same failing command ×3", "matched `unwrap()`".
    pub summary: String,
    pub response: GuardResponse,
    /// The correction sent to the agent (empty for a pause still open).
    pub message: String,
    /// Why the guard exists (its description).
    pub why: String,
    /// The tool item it acted on (the chip sits there); `None`: the step's
    /// text, or the turn.
    pub tool: Option<ItemId>,
    /// A rewind: what was dropped.
    pub dropped: Option<DroppedPartial>,
    /// A pause: the id of its [`Approval`](crate::Approval).
    pub pause: Option<Arc<str>>,
    /// A pause, once answered.
    pub answer: Option<GuardAnswer>,
    /// When a pause continued on its own because nobody answered within the
    /// timeout: the timeout in seconds (`0` when no one could answer, e.g.
    /// headless). Recorded separately from user answers in stats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_continued_secs: Option<u32>,
    /// The worker it fired for (`None`: the session's own agent).
    pub agent: Option<Arc<str>>,
    /// Estimated tokens it saved (a rewound edit's retry instead of a fix-up
    /// turn), when it can tell.
    pub tokens_saved: Option<u64>,
    /// Tokens it cost: a dropped partial, a judge's request.
    pub tokens_wasted: u64,
    /// Unix ms.
    pub at: i64,
    /// Other guards that fired on the same step at the same or a lower rung:
    /// only this firing acted (the highest rung: pause > rewind > nudge;
    /// ties' messages are combined into this one's), they are noted here,
    /// counted as fires, and sent nothing of their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<AlsoFired>,
}

/// A guard that fired on the step of another firing, which acted for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlsoFired {
    /// Its own firing id (its stats row).
    pub id: Arc<str>,
    pub guard: GuardId,
    pub name: String,
    /// Its chip line ("same call ×3").
    pub summary: String,
    /// The rung it would have taken alone.
    pub response: GuardResponse,
}

/// Approval option ids of a guard's pause (also accepted through
/// [`Command::Respond`](crate::Command::Respond); `guard-change` without
/// text there asks for another approach with no direction).
pub const GUARD_CONTINUE: &str = "guard-continue";
pub const GUARD_CHANGE: &str = "guard-change";
pub const GUARD_STOP: &str = "guard-stop";

/// A guard source that couldn't be used: reported, never fatal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardProblem {
    pub path: Option<PathBuf>,
    /// The guard, when the file got that far.
    pub guard: Option<GuardId>,
    pub error: String,
}

/// A guard's totals over every session (`guards.db` in the agent dir).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GuardStats {
    pub guard: GuardId,
    pub fires: u64,
    pub nudges: u64,
    pub rewinds: u64,
    pub pauses: u64,
    /// Pauses that continued on their own after nobody answered.
    #[serde(default)]
    pub auto_continues: u64,
    pub false_alarms: u64,
    pub tokens_saved: u64,
    pub tokens_wasted: u64,
    pub judge_cost_usd: f64,
    /// Unix ms of the latest firing.
    pub last_at: Option<i64>,
    /// Backtest hits the user marked helpful, and false alarms.
    #[serde(default)]
    pub backtest_helpful: u64,
    #[serde(default)]
    pub backtest_false_alarms: u64,
}

/// What the user did that corrected an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionKind {
    /// Denied an approval and said why.
    Denied,
    /// Threw the agent's edit away (Changes › Discard, `git restore`).
    Reverted,
    /// "Don't …", "stop …", "never …", "… instead of …" about something
    /// concrete the agent did.
    Steered,
}

/// Where a suggested guard stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionStatus {
    /// Waiting for the user.
    Open,
    /// Saved as a guard file.
    Saved,
    /// Dismissed: the same correction never suggests it again.
    Dismissed,
}

/// A guard drafted from a correction, validated, waiting for the user's
/// click ([`Event::GuardSuggestion`](crate::Event::GuardSuggestion)). It is
/// never saved on its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuardSuggestion {
    pub id: Arc<str>,
    /// The id it would be saved under (its file stem).
    pub guard: GuardId,
    pub name: String,
    pub kind: GuardKind,
    /// The guard file.
    pub text: String,
    /// What it would do, in one line ("rewind `rm -rf build` in bash").
    pub summary: String,
    pub correction: CorrectionKind,
    /// What the user said or did ("Don't delete the build folder…").
    pub because: String,
    /// The user made this correction before.
    pub repeated: bool,
    /// The backtest over recent chats: in how many it would have fired,
    /// and how many it read (the chat it comes from not counted).
    pub backtest_hits: u32,
    pub backtest_chats: u32,
    /// What drafting it cost (counted into the session's spend).
    pub cost_usd: f64,
    /// The model that drafted it, `provider/id`.
    pub model: Option<Arc<str>>,
    /// The project it is for.
    pub cwd: Option<PathBuf>,
    /// The session it comes from.
    pub session: Option<Arc<str>>,
    /// The transcript item it follows (the denied call, the steer).
    pub anchor: Option<ItemId>,
    pub status: SuggestionStatus,
    /// Unix ms.
    pub at: i64,
}
