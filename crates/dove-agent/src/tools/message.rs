//! Flock's coordination tools, one set per agent bound to its
//! [`Member`] of the bus (`subagent::bus`): `message`, `inbox`, `ack`,
//! `ask_agent`, `answer`, `agents`, `wait_agents`, `handoff`, and the
//! shared board's `tasks`, `task_add`, `task_claim`, `task_done`,
//! `task_release`.
//!
//! All are `read` tier (they touch no files) and shared: `inbox`,
//! `ask_agent` and `wait_agents` block their own call only.

use std::{sync::Arc, time::Duration};

use dove_agent_model::{BoardTask, Exit, MessageKind, TaskState};
use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{Tier, Tool, ToolCx, ToolOutput, ToolTier, task::fit_report, util};
use crate::{
    flow::SeatHandle,
    subagent::bus::{AgentsWaited, Asked, BRIEF, Member, Sent, Stored, parse_message_ref},
};

/// Prefix of an `ask_agent` result when the remote/local agent did not answer
/// before `timeout_seconds` elapsed.
pub(crate) const ASK_TIMED_OUT_PREFIX: &str = "No answer from @";

/// Whether an `ask_agent` tool output represents a real reply from the asked
/// agent (as opposed to a timeout or other non-answer).
pub(crate) fn ask_answered(output: &str) -> bool {
    let trimmed = output.trim_start();
    if trimmed.starts_with(ASK_TIMED_OUT_PREFIX) {
        return false;
    }
    let first_line = trimmed.lines().next().unwrap_or_default();
    first_line.starts_with('@') && first_line.contains(" answered question #")
}

/// `inbox`'s longest wait.
pub(crate) const MAX_INBOX_WAIT_SECS: u64 = 60;
/// `ask_agent`'s default and longest wait.
pub(crate) const ASK_WAIT_SECS: u64 = 120;
pub(crate) const MAX_ASK_WAIT_SECS: u64 = 300;
/// `wait_agents`' default and longest wait.
pub(crate) const AGENTS_WAIT_SECS: u64 = 300;
pub(crate) const MAX_AGENTS_WAIT_SECS: u64 = 600;

/// The names of [`flock_tools`], in their order.
pub(crate) const NAMES: [&str; 13] = [
    "message",
    "inbox",
    "ack",
    "ask_agent",
    "answer",
    "agents",
    "wait_agents",
    "handoff",
    "tasks",
    "task_add",
    "task_claim",
    "task_done",
    "task_release",
];

/// Those every agent has in its tool list (`wait_agents` is in `gateway::CORE`
/// alongside `task`); the rest are on demand, except in a user's flow of
/// several agents.
pub(crate) const LISTED: [&str; 2] = ["message", "ask_agent"];

/// The static schema of `wait_agents`, used when building the session's listed
/// core tools without instantiating a `FlockTool` per member.
pub(crate) fn wait_agents_spec() -> ToolSpec {
    spec_for(Kind::WaitAgents)
}

/// The coordination tools for `member` (with its flow `seat`, if any, so
/// blocking waits release the seat while parked).
pub(crate) fn flock_tools(member: &Arc<Member>, seat: Option<SeatHandle>) -> Vec<Arc<dyn Tool>> {
    let tool = |kind| Arc::new(FlockTool { kind, member: member.clone(), seat: seat.clone() }) as Arc<dyn Tool>;
    [
        Kind::Message,
        Kind::Inbox,
        Kind::Ack,
        Kind::AskAgent,
        Kind::Answer,
        Kind::Agents,
        Kind::WaitAgents,
        Kind::Handoff,
        Kind::Tasks,
        Kind::TaskAdd,
        Kind::TaskClaim,
        Kind::TaskDone,
        Kind::TaskRelease,
    ]
    .into_iter()
    .map(tool)
    .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Message,
    Inbox,
    Ack,
    AskAgent,
    Answer,
    Agents,
    WaitAgents,
    Handoff,
    Tasks,
    TaskAdd,
    TaskClaim,
    TaskDone,
    TaskRelease,
}

struct FlockTool {
    kind: Kind,
    member: Arc<Member>,
    seat: Option<SeatHandle>,
}

const MESSAGE: &str = "Send a message to other agents of this Flock run. Use it when someone else's work depends on \
what you found or changed, to hand a result to the agent who needs it, or to report to your parent. Never for \
progress chatter.\n\n\
- `body`: the text. Start it with `[BLOCKER:topic]` when you can't go on without the reader: it ends their \
`wait_agents` at once.\n\
- `to`: an agent's name (`Worker2`), several separated by commas, `@parent`, `@children` (your workers), a role \
(`@worker`, `@runner`, `@reviewer`, `@lead`), `#flock` (everyone in the run; `@all` is the same) or a team \
channel (`#api`), or `#brief`: a fact, rule or decision everyone must know, as `topic: fact`; agents at work read \
it at their next step, later ones start with it, and nobody is woken. Leave `to` out when replying with `reply_to`: \
the reply goes to the same conversation.\n\
- `reply_to`: the id of the message you answer (`12` or `#12`), keeping the thread together.\n\
- `requires_ack`: ask recipients to confirm with `ack` (for instructions they must not miss).\n\
- `members`: create or extend the `to` team channel with these agents (leads only).\n\n\
The recipient sees it at its next step if it is working, or is woken if it is idle. Messages to an agent that has \
finished fail; the error says how to reach it.";

const INBOX: &str = "Read the messages sent to you, oldest first, and mark them read. New messages also appear on \
their own as a short <flock-briefing> at your next step; use `inbox` for their full text, or to wait for a reply.\n\n\
- `unread_only` (default true): false shows recent read ones too.\n\
- `wait_seconds` (0–60, default 0): when nothing is unread, wait up to this long for a message to arrive.\n\
- `limit` (default 20).\n\
- `query`: instead, search everything said in this run (any sender or recipient) for these words, newest first: \
what was decided, who said what.";

const ACK: &str = "Confirm you received and will act on a message, typically one that asked for it \
(`requires_ack`). `message`: its id.";

const ASK_AGENT: &str = "Ask one agent a question and wait for its answer. Use it only when you cannot continue \
without the answer; otherwise `message` and keep working.\n\n\
- `to`: an agent's name or `@parent`. One that has finished comes back to answer from what it knows: ask it rather \
than working out again what it did and why.\n\
- `timeout_seconds` (default 120, at most 300): after it you get control back; a later answer reaches you in a \
briefing.\n\
Don't ask your parent while it waits on you inside `task`: it only reads messages once your batch is done.";

const ANSWER: &str = "Answer a question another agent asked you with `ask_agent`; it is blocked until you do. \
`question_id`: the question's id from your briefing or `inbox`; `text`: the answer.";

const AGENTS: &str = "List the agents of this Flock run: name, role, status (working, idle, waiting, done), model, \
the board task each holds, its assignment, what it is doing now and the files it changed; plus the run's channels, \
the board's counts and other Flock sessions.";

const HANDOFF: &str = "Pass your work to another agent of the run: your claimed board task moves to it, and it gets \
your `summary` as a message. Use it when another agent is better placed to finish (it owns the code, or you are \
about to stop). The summary is all it gets from you: what is done, what is left, what you tried that failed, \
where to look.";

const TASKS: &str = "Show this run's shared task board: every task with its id (`T-3`), status (open, claimed, done, \
dropped), holder and latest note. Check it before starting work, so you take an open task instead of redoing \
someone else's.";

const TASK_ADD: &str = "Add work to the run's shared board, usually as the lead before spawning workers: one task \
per independent piece of work, titled so it is clear which agent should take it. Give `title` and `detail`, or \
`items: [{title, detail}]` for several at once.";

const TASK_CLAIM: &str = "Claim a board task before working on it. A claim is exclusive: if another agent holds it, \
the claim fails and names the holder, so pick another. You hold one task at a time. `id`: `T-3`.";

const TASK_DONE: &str = "Mark your claimed task done, with a `note` saying what you did and where (files, \
results). The lead can close any task. `id`: `T-3`.";

const TASK_RELEASE: &str = "Give a task back to the board (open again) when you stop without finishing it; the \
`note` tells the next claimer what you tried. `drop: true` marks it dropped instead (it won't be done). `id`: `T-3`.";

const WAIT_AGENTS: &str = "Wait for the agents you started with `task` while staying reachable. Returns when they \
have all finished, or as soon as someone writes to you (a question from a worker, a message), or after \
`timeout_seconds` (default 300, at most 600). You get the results of every worker that finished, in full, and \
the new messages; answer what needs answering, then call it again until everyone is done.\n\n\
- `names`: wait for these workers only (default: all of yours still running).";

fn spec_for(kind: Kind) -> ToolSpec {
    let id = json!({ "type": "string", "description": "A task id, e.g. \"T-3\"" });
    let (name, description, parameters) = match kind {
        Kind::Message => (
            "message",
            MESSAGE,
            json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "Agent name(s), @parent, @children, @<role>, #flock, #brief, #<channel>" },
                    "body": { "type": "string" },
                    "reply_to": { "type": ["integer", "string"], "description": "Id of the message this replies to" },
                    "requires_ack": { "type": "boolean" },
                    "members": { "type": "array", "items": { "type": "string" }, "description": "Create/extend the #channel with these agents" },
                },
                "required": ["body"],
            }),
        ),
        Kind::Inbox => (
            "inbox",
            INBOX,
            json!({
                "type": "object",
                "properties": {
                    "unread_only": { "type": "boolean" },
                    "wait_seconds": { "type": "integer", "minimum": 0, "maximum": MAX_INBOX_WAIT_SECS },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "query": { "type": "string", "description": "Search this run's messages instead" },
                },
            }),
        ),
        Kind::Ack => (
            "ack",
            ACK,
            json!({
                "type": "object",
                "properties": { "message": { "type": ["integer", "string"] } },
                "required": ["message"],
            }),
        ),
        Kind::AskAgent => (
            "ask_agent",
            ASK_AGENT,
            json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string" },
                    "question": { "type": "string" },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": MAX_ASK_WAIT_SECS },
                },
                "required": ["to", "question"],
            }),
        ),
        Kind::Answer => (
            "answer",
            ANSWER,
            json!({
                "type": "object",
                "properties": {
                    "question_id": { "type": ["integer", "string"] },
                    "text": { "type": "string" },
                },
                "required": ["question_id", "text"],
            }),
        ),
        Kind::Agents => ("agents", AGENTS, json!({ "type": "object", "properties": {} })),
        Kind::Handoff => (
            "handoff",
            HANDOFF,
            json!({
                "type": "object",
                "properties": { "to": { "type": "string" }, "summary": { "type": "string" } },
                "required": ["to", "summary"],
            }),
        ),
        Kind::Tasks => ("tasks", TASKS, json!({ "type": "object", "properties": {} })),
        Kind::TaskAdd => (
            "task_add",
            TASK_ADD,
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "detail": { "type": "string" },
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": { "title": { "type": "string" }, "detail": { "type": "string" } },
                            "required": ["title"],
                        },
                    },
                },
            }),
        ),
        Kind::TaskClaim => ("task_claim", TASK_CLAIM, json!({ "type": "object", "properties": { "id": id }, "required": ["id"] })),
        Kind::TaskDone => (
            "task_done",
            TASK_DONE,
            json!({
                "type": "object",
                "properties": { "id": id, "note": { "type": "string" } },
                "required": ["id"],
            }),
        ),
        Kind::TaskRelease => (
            "task_release",
            TASK_RELEASE,
            json!({
                "type": "object",
                "properties": { "id": id, "note": { "type": "string" }, "drop": { "type": "boolean" } },
                "required": ["id"],
            }),
        ),
        Kind::WaitAgents => (
            "wait_agents",
            WAIT_AGENTS,
            json!({
                "type": "object",
                "properties": {
                    "names": { "type": "array", "items": { "type": "string" } },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": MAX_AGENTS_WAIT_SECS },
                },
            }),
        ),
    };
    ToolSpec { name: name.into(), description: description.into(), parameters, strict: false }
}

impl Tool for FlockTool {
    fn spec(&self) -> ToolSpec {
        spec_for(self.kind)
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        if self.kind == Kind::AskAgent {
            return match self.ask(&args, cx) {
                Ok((text, timed_out)) => {
                    let mut output = util::ok(text);
                    if timed_out {
                        output.details.exit = Some(Exit::Timeout);
                    }
                    output
                }
                Err(error) => util::err(error),
            };
        }
        let result = match self.kind {
            Kind::Message => self.message(&args),
            Kind::Inbox => self.inbox(&args, cx),
            Kind::Ack => self.ack(&args),
            Kind::AskAgent => unreachable!("handled above"),
            Kind::Answer => self.answer(&args),
            Kind::Agents => self.member.roster(),
            Kind::WaitAgents => self.wait_agents(&args, cx),
            Kind::Handoff => self.handoff(&args),
            Kind::Tasks => self.member.tasks().map(|tasks| render_board(&tasks)),
            Kind::TaskAdd => self.task_add(&args),
            Kind::TaskClaim => self.task_claim(&args),
            Kind::TaskDone => self.task_done(&args),
            Kind::TaskRelease => self.task_release(&args),
        };
        match result {
            Ok(text) => util::ok(text),
            Err(error) => util::err(error),
        }
    }
}

impl FlockTool {
    fn message(&self, args: &Json) -> Result<String, String> {
        let body = util::str_arg(args, "body").unwrap_or_default();
        let reply_to = ref_arg(args, "reply_to")?;
        let members: Vec<String> = args
            .get("members")
            .and_then(Json::as_array)
            .map(|list| list.iter().filter_map(Json::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let requires_ack = util::bool_arg(args, "requires_ack").unwrap_or(false);
        let sent = self.member.send(util::str_arg(args, "to"), body, reply_to, requires_ack, &members)?;
        Ok(render_sent("Sent", &sent))
    }

    fn inbox(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let unread_only = util::bool_arg(args, "unread_only").unwrap_or(true);
        let limit = util::num_arg(args, "limit").map_or(20, |n| n.clamp(1.0, 100.0) as usize);
        if let Some(query) = util::str_arg(args, "query").filter(|query| !query.trim().is_empty()) {
            let found = self.member.search(query, limit)?;
            if found.is_empty() {
                return Ok(format!("Nothing in this run mentions \"{}\".", query.trim()));
            }
            return Ok(found
                .iter()
                .map(|row| format!("#{} @{} → {}: {}", row.id, row.from, row.to, row.body))
                .collect::<Vec<_>>()
                .join("\n\n"));
        }
        let wait = util::num_arg(args, "wait_seconds").map_or(0, |n| n.max(0.0) as u64).min(MAX_INBOX_WAIT_SECS);
        let _yielded = (wait > 0).then(|| self.seat.as_ref().map(|seat| seat.yield_seat(cx.abort))).flatten();
        let rows = self.member.inbox(unread_only, limit, Duration::from_secs(wait), cx.abort)?;
        if rows.is_empty() {
            return Ok(match (unread_only, wait) {
                (true, 0) => "No unread messages.".to_owned(),
                (true, _) => format!("No message arrived within {wait}s."),
                (false, _) => "No messages yet.".to_owned(),
            });
        }
        Ok(rows.iter().map(|row| render_message(row, !unread_only, cx)).collect::<Vec<_>>().join("\n\n"))
    }

    fn wait_agents(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let names: Vec<String> = args
            .get("names")
            .and_then(Json::as_array)
            .map(|list| list.iter().filter_map(Json::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let timeout = util::num_arg(args, "timeout_seconds").map_or(AGENTS_WAIT_SECS, |n| n.max(1.0) as u64).min(MAX_AGENTS_WAIT_SECS);
        let _yielded = self.seat.as_ref().map(|seat| seat.yield_seat(cx.abort));
        let waited = self.member.wait_agents(&names, Duration::from_secs(timeout), cx.abort)?;
        Ok(render_waited(&waited, timeout, cx))
    }

    fn ack(&self, args: &Json) -> Result<String, String> {
        let id = ref_arg(args, "message")?.ok_or("Say which message (`message`: its id).")?;
        let message = self.member.ack(id)?;
        Ok(format!("Acknowledged #{} from @{}.", message.id, message.from))
    }

    fn ask(&self, args: &Json, cx: &ToolCx) -> Result<(String, bool), String> {
        let to = util::str_arg(args, "to").unwrap_or_default();
        let question = util::str_arg(args, "question").unwrap_or_default();
        let timeout = util::num_arg(args, "timeout_seconds").map_or(ASK_WAIT_SECS, |n| n.max(1.0) as u64).min(MAX_ASK_WAIT_SECS);
        let _yielded = self.seat.as_ref().map(|seat| seat.yield_seat(cx.abort));
        match self.member.ask(to, question, Duration::from_secs(timeout), cx.abort)? {
            Asked::Answered { question, answer } => {
                Ok((format!("@{} answered question #{question} (answer #{}):\n{}", answer.from, answer.id, answer.body), false))
            }
            Asked::TimedOut { question, to } => Ok((
                format!(
                    "{ASK_TIMED_OUT_PREFIX}{to} within {timeout}s (question #{question}). Its answer will reach you in a briefing \
                     when it comes; carry on with what you can, or ask again."
                ),
                true,
            )),
        }
    }

    fn answer(&self, args: &Json) -> Result<String, String> {
        let question = ref_arg(args, "question_id")?.ok_or("Say which question (`question_id`).")?;
        let text = util::str_arg(args, "text").unwrap_or_default();
        let sent = self.member.answer(question, text)?;
        Ok(render_sent(&format!("Answered question #{question}:"), &sent))
    }

    fn handoff(&self, args: &Json) -> Result<String, String> {
        let to = util::str_arg(args, "to").unwrap_or_default();
        let summary = util::str_arg(args, "summary").unwrap_or_default();
        let (sent, task) = self.member.handoff(to, summary)?;
        let who = sent.receipts.first().map_or_else(|| to.to_owned(), |(name, _)| format!("@{name}"));
        Ok(match task {
            Some(task) => format!("Handed {} \"{}\" to {who} with your summary (message #{}).", task.id, task.title, sent.id),
            None => format!("You held no board task; sent {who} your summary (message #{}).", sent.id),
        })
    }

    fn task_add(&self, args: &Json) -> Result<String, String> {
        let mut items = Vec::new();
        if let Some(list) = args.get("items").and_then(Json::as_array) {
            for item in list {
                let title = util::str_arg(item, "title").unwrap_or_default().to_owned();
                items.push((title, util::str_arg(item, "detail").map(str::to_owned)));
            }
        }
        if let Some(title) = util::str_arg(args, "title") {
            items.push((title.to_owned(), util::str_arg(args, "detail").map(str::to_owned)));
        }
        let added = self.member.task_add(&items)?;
        let ids: Vec<String> = added.iter().map(|task| format!("{} \"{}\"", task.id, task.title)).collect();
        Ok(format!("Added {}.", ids.join(", ")))
    }

    fn task_claim(&self, args: &Json) -> Result<String, String> {
        let task = self.member.task_claim(util::str_arg(args, "id").unwrap_or_default())?;
        let mut out = format!("You hold {} \"{}\".", task.id, task.title);
        if let Some(detail) = &task.detail {
            out.push_str(&format!("\n{detail}"));
        }
        if let Some(note) = &task.note {
            out.push_str(&format!("\nNote from before: {note}"));
        }
        Ok(out)
    }

    fn task_done(&self, args: &Json) -> Result<String, String> {
        let task = self.member.task_done(util::str_arg(args, "id").unwrap_or_default(), util::str_arg(args, "note"))?;
        Ok(format!("{} \"{}\" is done.", task.id, task.title))
    }

    fn task_release(&self, args: &Json) -> Result<String, String> {
        let drop = util::bool_arg(args, "drop").unwrap_or(false);
        let task = self.member.task_release(util::str_arg(args, "id").unwrap_or_default(), util::str_arg(args, "note"), drop)?;
        Ok(match task.status {
            TaskState::Dropped => format!("Dropped {} \"{}\".", task.id, task.title),
            _ => format!("{} \"{}\" is open again.", task.id, task.title),
        })
    }
}

/// A message id argument: `12`, `"12"` or `"#12"`.
fn ref_arg(args: &Json, key: &str) -> Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Number(n)) => n.as_i64().filter(|n| *n > 0).map(Some).ok_or(format!("`{key}` must be a message id.")),
        Some(Json::String(text)) => parse_message_ref(text).map(Some).ok_or(format!("`{key}` must be a message id (12 or #12).")),
        Some(_) => Err(format!("`{key}` must be a message id.")),
    }
}

fn render_sent(verb: &str, sent: &Sent) -> String {
    if sent.id == 0 && sent.receipts.is_empty() {
        return "Suppressed low-signal acknowledgement (Zero-Ack Law); no peer woken — continue working.".to_owned();
    }
    if sent.channel.as_deref() == Some(BRIEF) {
        return format!(
            "Recorded in the team's brief (#{}): agents at work read it at their next step, later ones start with it.",
            sent.id
        );
    }
    let receipts: Vec<String> = sent.receipts.iter().map(|(name, receipt)| format!("@{name} ({})", receipt.describe())).collect();
    match &sent.channel {
        Some(channel) => format!("{verb} #{} to {channel}: {}.", sent.id, receipts.join(", ")),
        None => format!("{verb} #{} to {}.", sent.id, receipts.join(", ")),
    }
}

fn render_message(row: &Stored, show_read: bool, cx: &ToolCx) -> String {
    let mut head = match row.kind {
        MessageKind::Question => format!("Question #{} from @{} (reply with `answer`, question_id {})", row.id, row.from, row.id),
        MessageKind::Answer => format!("Answer #{} from @{}", row.id, row.from),
        MessageKind::Handoff => format!("Handoff #{} from @{}", row.id, row.from),
        MessageKind::Message => format!("#{} from @{}", row.id, row.from),
        MessageKind::Result => return render_result(row, cx),
    };
    if row.conversation.starts_with('#') {
        head.push_str(&format!(" in {}", row.conversation));
    }
    if let Some(parent) = row.reply_to {
        head.push_str(&format!(" (reply to #{parent})"));
    }
    if row.requires_ack && row.acked_at.is_none() {
        head.push_str(&format!(" [ack requested: `ack` {}]", row.id));
    }
    if show_read && row.read_at.is_some() {
        head.push_str(" [read]");
    }
    format!("{head}:\n{}", row.body)
}

/// A finished worker's report (`<agent-report>`), whole up to
/// [`super::task::REPORT_INLINE_CHARS`], else cut and saved as an artifact.
fn render_result(row: &Stored, cx: &ToolCx) -> String {
    let report = fit_report(&row.body, &format!("result-{}-{}", row.from, row.id), cx.artifacts_dir);
    format!("Result #{} from @{}:\n{report}", row.id, row.from)
}

fn render_waited(waited: &AgentsWaited, timeout: u64, cx: &ToolCx) -> String {
    let mut parts = Vec::new();
    let finished: Vec<String> = waited.results.iter().map(|row| format!("@{}", row.from)).collect();
    let mut status = match (finished.is_empty(), waited.running.is_empty()) {
        (_, true) => "Every awaited worker has finished.".to_owned(),
        (true, false) if waited.timed_out => format!("No worker finished within {timeout}s."),
        (true, false) => "No worker finished yet; you have mail.".to_owned(),
        (false, false) => format!("Finished: {}.", finished.join(", ")),
    };
    if !waited.running.is_empty() {
        let running: Vec<String> = waited.running.iter().map(|name| format!("@{name}")).collect();
        status.push_str(&format!(" Still running: {}; call `wait_agents` again when ready.", running.join(", ")));
    }
    parts.push(status);
    parts.extend(waited.results.iter().map(|row| render_result(row, cx)));
    if !waited.mail.is_empty() {
        parts.push("New messages:".to_owned());
        parts.extend(waited.mail.iter().map(|row| render_message(row, false, cx)));
    }
    parts.join("\n\n")
}

fn render_board(tasks: &[BoardTask]) -> String {
    if tasks.is_empty() {
        return "The board is empty.".to_owned();
    }
    let interrupted = tasks
        .iter()
        .filter(|task| task.status == TaskState::Open && task.note.as_deref().is_some_and(|note| note.starts_with("interrupted:")))
        .count();
    let head = match interrupted {
        0 => String::new(),
        1 => "1 task was interrupted when dove stopped; it is open again.\n".to_owned(),
        n => format!("{n} tasks were interrupted when dove stopped; they are open again.\n"),
    };
    head + &tasks
        .iter()
        .map(|task| {
            let state = match (task.status, &task.claimed_by) {
                (TaskState::Open, _) => "open".to_owned(),
                (TaskState::Claimed, Some(holder)) => format!("claimed by @{holder}"),
                (TaskState::Claimed, None) => "claimed".to_owned(),
                (TaskState::Done, Some(holder)) => format!("done by @{holder}"),
                (TaskState::Done, None) => "done".to_owned(),
                (TaskState::Dropped, _) => "dropped".to_owned(),
            };
            let mut line = format!("{} [{state}] {}", task.id, task.title);
            if let Some(detail) = &task.detail {
                line.push_str(&format!(" — {detail}"));
            }
            if let Some(note) = &task.note {
                line.push_str(&format!("\n  note: {note}"));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{subagent::bus::Hub, tools::testing::Harness};

    #[test]
    fn the_tools_drive_the_bus() {
        let h = Harness::new();
        let hub = Hub::new();
        let root = hub.join_root(None, None, Arc::new(|_| {}));
        let worker = root.join_child("Worker1", "worker", "fake/m1", None);
        let tools = flock_tools(&worker, None);
        let names: Vec<String> = tools.iter().map(|tool| tool.spec().name).collect();
        assert_eq!(
            names,
            [
                "message",
                "inbox",
                "ack",
                "ask_agent",
                "answer",
                "agents",
                "wait_agents",
                "handoff",
                "tasks",
                "task_add",
                "task_claim",
                "task_done",
                "task_release"
            ]
        );
        let lead_tools = flock_tools(&root, None);
        let call = |tools: &[Arc<dyn Tool>], name: &str, args: Json| {
            let tool = tools.iter().find(|tool| tool.spec().name == name).unwrap();
            let output = h.run(&**tool, args);
            (h.text(&output), output.is_error)
        };
        let run = |name: &str, args: Json| call(&tools, name, args);
        let lead = |name: &str, args: Json| call(&lead_tools, name, args);

        let (added, failed) = lead("task_add", json!({ "items": [{ "title": "parser" }, { "title": "lexer", "detail": "tokens" }] }));
        assert!(!failed && added.contains("T-1 \"parser\", T-2 \"lexer\""), "{added}");
        let (claimed, _) = run("task_claim", json!({ "id": "T-2" }));
        assert!(claimed.starts_with("You hold T-2 \"lexer\".\ntokens"), "{claimed}");
        let (board, _) = run("tasks", json!({}));
        assert!(board.contains("T-2 [claimed by @Worker1] lexer — tokens"), "{board}");

        let (sent, _) = run("message", json!({ "to": "@parent", "body": "lexer started", "requires_ack": true }));
        assert!(sent.starts_with("Sent #1 to @Flock"), "{sent}");
        let (inbox, _) = lead("inbox", json!({}));
        assert!(inbox.contains("#1 from @Worker1 [ack requested: `ack` 1]:\nlexer started"), "{inbox}");
        assert_eq!(lead("ack", json!({ "message": "#1" })).0, "Acknowledged #1 from @Worker1.");
        assert!(run("message", json!({ "body": "hi" })).1, "a message needs a recipient");
        assert_eq!(run("inbox", json!({ "query": "LEXER" })).0, "#1 @Worker1 → Flock: lexer started");
        assert!(run("inbox", json!({ "query": "parser" })).0.starts_with("Nothing in this run mentions"));

        let (roster, _) = run("agents", json!({}));
        assert!(roster.contains("@Worker1 (you) — worker, starting, fake/m1 — holds T-2 \"lexer\""), "{roster}");
        assert_eq!(run("task_done", json!({ "id": "T-2", "note": "in lexer.rs" })).0, "T-2 \"lexer\" is done.");
        assert_eq!(lead("task_release", json!({ "id": "T-1", "drop": true })).0, "Dropped T-1 \"parser\".");
    }
}
