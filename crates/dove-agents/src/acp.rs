//! External Agent Client Protocol (ACP) CLI agents (such as Google
//! Antigravity CLI, `agy acp`).
//!
//! Each ACP agent runs as an unmodified child CLI over NDJSON stdio
//! (`initialize` → `session/new` → `session/prompt` / `session/update` /
//! `session/request_permission` / `session/cancel`) and translates its
//! protocol directly into Dove's [`Session`] [`Command`]/[`Event`] stream.

use std::{
    collections::{HashMap, VecDeque},
    io::{self, BufRead, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, ExitStatus, Stdio},
    sync::Arc,
};

use anyhow::Context as _;
use dove_os::process::{Ended, ProcessTree, ended};
use serde_json::{Value, json};

/// Maximum NDJSON line length accepted on ACP child stdout before dropping the line.
const MAX_STDOUT_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum diagnostic line length buffered from ACP child stderr.
const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;
/// Capacity of the non-blocking stdin writer queue between `Runner` and the writer thread.
const STDIN_QUEUE_CAPACITY: usize = 64;

use crate::model::{
    AgentInfo, Approval, ApprovalKind, ApprovalOption, Attachment, Command, Diff, Event, InstallState, Item, ItemId, ModelInfo,
    NoticeLevel, PlanEntry, PlanStatus, Session, StartOptions, Status, ToolCall, ToolKind, ToolStatus, Usage,
};

/// Provider prefix used in Dove model selectors for ACP CLI agents
/// (`"acp/antigravity"` or `"acp/antigravity/<model-id>"`).
pub const MODEL_PREFIX: &str = "acp/";

/// Built-in ACP agent id for Google Antigravity CLI (`agy`).
pub const ANTIGRAVITY_ID: &str = "antigravity";

/// One discovered external ACP CLI agent that Dove can spawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpAgent {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub description: Arc<str>,
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl AcpAgent {
    /// Dove model selector for starting a session with this agent (`"acp/<id>"`).
    pub fn model_selector(&self) -> Arc<str> {
        format!("{MODEL_PREFIX}{}", self.id).into()
    }

    /// Describe this agent for [`AgentInfo`].
    pub fn info(&self) -> AgentInfo {
        AgentInfo {
            name: self.name.clone(),
            description: self.description.clone(),
            version: None,
            install: InstallState::Installed,
            signed_in: Some(true),
        }
    }
}

/// Split an ACP model selector (`"acp/antigravity"` or
/// `"acp/antigravity/gemini-4-neon-high"`) into `(agent_id, optional_model_id)`.
pub fn parse_model_selector(selector: &str) -> Option<(&str, Option<&str>)> {
    let rest = selector.strip_prefix(MODEL_PREFIX)?;
    if rest.is_empty() {
        return None;
    }
    match rest.split_once('/') {
        Some((agent, model)) if !agent.is_empty() => Some((agent, (!model.is_empty()).then_some(model))),
        None => Some((rest, None)),
        _ => None,
    }
}

/// Discover installed ACP CLI agents on this machine (currently Google
/// Antigravity CLI `agy`).
pub fn discover() -> Vec<AcpAgent> {
    let mut agents = Vec::new();
    if let Some(program) = find_agy() {
        agents.push(AcpAgent {
            id: ANTIGRAVITY_ID.into(),
            name: "Antigravity CLI".into(),
            description: "Google Antigravity CLI (agy acp) using your existing CLI sign-in".into(),
            program,
            args: vec!["acp".into(), "--disable-telemetry".into()],
        });
    }
    agents
}

/// Locate the `agy` CLI binary: `DOVE_AGY_PATH`, `PATH`, then standard OS
/// install locations (including macOS `/Applications/Gemini.app/Contents/Helpers/agy`).
pub fn find_agy() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("DOVE_AGY_PATH").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(override_path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(found) = dove_os::paths::find_program("agy") {
        return Some(found);
    }
    agy_candidate_paths().into_iter().find(|candidate| candidate.is_file())
}

fn agy_candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    {
        paths.push(PathBuf::from("/Applications/Gemini.app/Contents/Helpers/agy"));
        paths.push(PathBuf::from("/Applications/Antigravity.app/Contents/Helpers/agy"));
        if let Some(home) = dove_home::home_dir() {
            paths.push(home.join("Applications/Gemini.app/Contents/Helpers/agy"));
            paths.push(home.join("Applications/Antigravity.app/Contents/Helpers/agy"));
            paths.push(home.join(".local/bin/agy"));
        }
        paths.push(PathBuf::from("/opt/homebrew/bin/agy"));
        paths.push(PathBuf::from("/usr/local/bin/agy"));
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = dove_home::home_dir() {
            paths.push(home.join(".local/bin/agy"));
        }
        paths.push(PathBuf::from("/usr/local/bin/agy"));
        paths.push(PathBuf::from("/usr/bin/agy"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local = PathBuf::from(local);
            // Where Google's `install.ps1` puts it.
            paths.push(local.join("agy").join("bin").join("agy.exe"));
            paths.push(local.join("Programs").join("Antigravity").join("agy.exe"));
            paths.push(local.join("Programs").join("Gemini").join("agy.exe"));
        }
    }
    paths
}

/// A path from the agent: `agy` on Windows reports locations as
/// `/C:/Users/...`; drop the slash before the drive letter.
fn agent_path(path: &str) -> PathBuf {
    let bytes = path.as_bytes();
    let drive_with_slash =
        bytes.len() >= 4 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' && matches!(bytes[3], b'/' | b'\\');
    PathBuf::from(if drive_with_slash { &path[1..] } else { path })
}

/// ACP's `auth_required` error code.
const AUTH_REQUIRED: i64 = -32000;

/// `message`, plus how to sign in when the error says the agent isn't signed
/// in: ACP agents sign in through their own CLI, not through Dove.
fn with_sign_in_hint(agent: &AcpAgent, code: Option<i64>, message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let auth = code == Some(AUTH_REQUIRED)
        || ["auth", "sign in", "signed in", "log in", "logged in", "login"].iter().any(|needle| lower.contains(needle));
    if !auth {
        return message.to_owned();
    }
    let program = agent.program.file_stem().map_or_else(|| agent.name.to_string(), |stem| stem.to_string_lossy().into_owned());
    format!("{message}. Run `{program}` in a terminal once to sign in, then start a new task.")
}

/// Child process plus its OS process tree (Job Object on Windows, process group
/// on Unix). Dropping it always kills the whole tree and reaps the direct child
/// if it has not already been waited on.
struct ManagedChild {
    child: Child,
    tree: ProcessTree,
    reaped: bool,
}

impl ManagedChild {
    fn spawn(
        agent: &AcpAgent,
        cwd: &Path,
    ) -> anyhow::Result<(Self, std::process::ChildStdin, std::process::ChildStdout, Option<std::process::ChildStderr>)> {
        let mut command = ProcessCommand::new(&agent.program);
        command.args(&agent.args).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        ProcessTree::prepare(&mut command);
        let mut child = command.spawn().with_context(|| format!("starting {} ({})", agent.name, agent.program.display()))?;
        let tree = match ProcessTree::adopt(&child) {
            Ok(tree) => tree,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err).with_context(|| format!("adopting process tree for {} ({})", agent.name, agent.program.display()));
            }
        };
        tree.kill_at_exit();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let managed = Self { child, tree, reaped: false };
        let stdin = stdin.context("ACP child has no stdin")?;
        let stdout = stdout.context("ACP child has no stdout")?;
        Ok((managed, stdin, stdout, stderr))
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait();
        if status.is_ok() {
            self.reaped = true;
        }
        status
    }

    fn kill_and_wait(&mut self) -> Option<ExitStatus> {
        self.tree.kill();
        if self.reaped {
            return None;
        }
        let _ = self.child.kill();
        self.wait().ok()
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.tree.kill();
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BoundedLine {
    /// Complete line (excluding trailing `\r`/`\n`), lossily decoded as UTF-8.
    Line(String),
    /// Line exceeded the configured byte cap; remaining bytes through `\n`/EOF
    /// were discarded in constant memory.
    TooLong { total_bytes: usize },
}

/// Read one `\n`-terminated line up to `max_bytes` using lossy UTF-8 decoding.
/// Lines exceeding `max_bytes` are drained without growing memory so a giant
/// payload or non-UTF-8 byte cannot OOM or abort the stream.
fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<BoundedLine>> {
    let mut buf = Vec::new();
    let mut total_bytes: usize = 0;
    let mut exceeded = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            if total_bytes == 0 {
                return Ok(None);
            }
            break;
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let slice = match newline {
            Some(pos) => &available[..pos],
            None => available,
        };
        total_bytes = total_bytes.saturating_add(slice.len());
        if !exceeded {
            if buf.len().saturating_add(slice.len()) > max_bytes {
                exceeded = true;
                buf.clear();
                buf.shrink_to_fit();
            } else {
                buf.extend_from_slice(slice);
            }
        }
        let consume = match newline {
            Some(pos) => pos + 1,
            None => available.len(),
        };
        reader.consume(consume);
        if newline.is_some() {
            if exceeded {
                return Ok(Some(BoundedLine::TooLong { total_bytes }));
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(BoundedLine::Line(String::from_utf8_lossy(&buf).into_owned())));
        }
    }
    if exceeded {
        return Ok(Some(BoundedLine::TooLong { total_bytes }));
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(BoundedLine::Line(String::from_utf8_lossy(&buf).into_owned())))
}

/// Start an external ACP CLI agent session in `options.cwd`.
pub fn start(agent: &AcpAgent, options: StartOptions) -> anyhow::Result<Session> {
    let (managed, stdin, stdout, stderr) = ManagedChild::spawn(agent, &options.cwd)?;

    let (cmd_tx, cmd_rx) = smol::channel::unbounded::<Command>();
    let (evt_tx, evt_rx) = smol::channel::unbounded::<Event>();
    let (loop_tx, loop_rx) = smol::channel::unbounded::<LoopMsg>();
    let (stdin_tx, stdin_rx) = smol::channel::bounded::<String>(STDIN_QUEUE_CAPACITY);

    // Write serialized NDJSON frames on a dedicated thread so large base64
    // payloads cannot block `Runner` from handling `Cancel` or `Close`.
    let stdin_name = agent.id.clone();
    std::thread::Builder::new().name(format!("dove-acp-in-{stdin_name}")).spawn(move || {
        let mut stdin = stdin;
        while let Ok(line) = stdin_rx.recv_blocking() {
            if let Err(err) = stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()) {
                log::debug!("acp[{stdin_name}] stdin write ended: {err}");
                break;
            }
        }
    })?;

    // Forward UI commands into the coordinator loop.
    let cmd_forward = loop_tx.clone();
    std::thread::Builder::new().name(format!("dove-acp-cmd-{}", agent.id)).spawn(move || {
        while let Ok(command) = cmd_rx.recv_blocking() {
            let close = matches!(command, Command::Close);
            if cmd_forward.send_blocking(LoopMsg::Command(command)).is_err() || close {
                break;
            }
        }
        let _ = cmd_forward.send_blocking(LoopMsg::Command(Command::Close));
    })?;

    // Drain stderr so the child never blocks on full stderr pipes.
    if let Some(stderr) = stderr {
        let name = agent.id.clone();
        std::thread::Builder::new().name(format!("dove-acp-err-{name}")).spawn(move || {
            let mut reader = BufReader::new(stderr);
            loop {
                match read_bounded_line(&mut reader, MAX_STDERR_LINE_BYTES) {
                    Ok(Some(BoundedLine::Line(line))) => {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            log::debug!("acp[{name}] stderr: {trimmed}");
                        }
                    }
                    Ok(Some(BoundedLine::TooLong { total_bytes })) => {
                        log::debug!("acp[{name}] stderr: dropped oversized line ({total_bytes} bytes)");
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        })?;
    }

    // Read NDJSON lines from child stdout into the coordinator loop.
    let stdout_forward = loop_tx.clone();
    let stdout_name = agent.id.clone();
    std::thread::Builder::new().name(format!("dove-acp-out-{stdout_name}")).spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_bounded_line(&mut reader, MAX_STDOUT_LINE_BYTES) {
                Ok(Some(BoundedLine::Line(line))) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(trimmed) {
                        Ok(value) => {
                            if stdout_forward.send_blocking(LoopMsg::Message(value)).is_err() {
                                break;
                            }
                        }
                        Err(err) => log::debug!("acp[{stdout_name}] ignoring non-JSON stdout line: {err}"),
                    }
                }
                Ok(Some(BoundedLine::TooLong { total_bytes })) => {
                    log::warn!("acp[{stdout_name}] dropping oversized stdout line ({total_bytes} bytes > {MAX_STDOUT_LINE_BYTES})");
                }
                Ok(None) => break,
                Err(err) => {
                    log::debug!("acp[{stdout_name}] stdout read ended: {err}");
                    break;
                }
            }
        }
        let _ = stdout_forward.send_blocking(LoopMsg::Eof);
    })?;

    let agent_clone = agent.clone();
    std::thread::Builder::new().name(format!("dove-acp-{}", agent.id)).spawn(move || {
        let mut runner = Runner::new(agent_clone, options, managed, stdin_tx, evt_tx);
        runner.run(loop_rx);
    })?;

    Ok(Session::new(cmd_tx, evt_rx))
}

enum LoopMsg {
    Command(Command),
    Message(Value),
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestKind {
    Initialize,
    NewSession,
    Prompt,
    SetModel,
}

struct Runner {
    agent: AcpAgent,
    options: StartOptions,
    managed: ManagedChild,
    stdin_tx: Option<smol::channel::Sender<String>>,
    events: smol::channel::Sender<Event>,
    next_id: u64,
    item_seq: u64,
    session_id: Option<String>,
    pending_requests: HashMap<u64, RequestKind>,
    pending_permissions: HashMap<Arc<str>, Value>,
    queued_prompts: VecDeque<(String, Vec<Attachment>)>,
    prompt_in_flight: bool,
    auto_approve: bool,
    exited: bool,
    current_assistant: Option<ItemId>,
    current_thinking: Option<ItemId>,
    tools: HashMap<String, ToolCall>,
    plan_id: Option<ItemId>,
    pending_model: Option<String>,
}

impl Runner {
    fn new(
        agent: AcpAgent,
        options: StartOptions,
        managed: ManagedChild,
        stdin_tx: smol::channel::Sender<String>,
        events: smol::channel::Sender<Event>,
    ) -> Self {
        let pending_model = options
            .model
            .as_deref()
            .and_then(|sel| parse_model_selector(sel).and_then(|(_, model)| model).or(Some(sel)))
            .filter(|m| !m.is_empty() && !m.starts_with(MODEL_PREFIX))
            .map(str::to_owned);
        Self {
            agent,
            options,
            managed,
            stdin_tx: Some(stdin_tx),
            events,
            next_id: 1,
            item_seq: 1,
            session_id: None,
            pending_requests: HashMap::new(),
            pending_permissions: HashMap::new(),
            queued_prompts: VecDeque::new(),
            prompt_in_flight: false,
            auto_approve: false,
            exited: false,
            current_assistant: None,
            current_thinking: None,
            tools: HashMap::new(),
            plan_id: None,
            pending_model,
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send_blocking(event);
    }

    fn next_item_id(&mut self, prefix: &str) -> ItemId {
        let id = format!("acp-{prefix}-{}", self.item_seq);
        self.item_seq += 1;
        id.into()
    }

    fn write_json(&mut self, value: &Value) -> anyhow::Result<()> {
        let mut line = serde_json::to_string(value)?;
        line.push('\n');
        let tx = self.stdin_tx.as_ref().context("ACP stdin is closed")?;
        match tx.try_send(line) {
            Ok(()) => Ok(()),
            Err(smol::channel::TrySendError::Full(_)) => anyhow::bail!("ACP stdin queue is full"),
            Err(smol::channel::TrySendError::Closed(_)) => anyhow::bail!("ACP stdin closed"),
        }
    }

    fn send_request(&mut self, method: &str, params: Value, kind: RequestKind) -> anyhow::Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.pending_requests.insert(id, kind);
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        Ok(id)
    }

    fn send_notification(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    fn run(&mut self, loop_rx: smol::channel::Receiver<LoopMsg>) {
        self.emit(Event::Status(Status::Starting));
        if let Err(err) = self.send_request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": "dove",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
            RequestKind::Initialize,
        ) {
            self.fail_and_exit(format!("ACP initialize failed: {err:#}"));
            return;
        }

        while let Ok(msg) = loop_rx.recv_blocking() {
            match msg {
                LoopMsg::Command(Command::Close) => break,
                LoopMsg::Command(command) => self.handle_command(command),
                LoopMsg::Message(value) => self.handle_message(value),
                LoopMsg::Eof => {
                    self.handle_eof();
                    return;
                }
            }
            if self.exited {
                return;
            }
        }

        if self.exited {
            return;
        }
        self.exited = true;
        self.stdin_tx = None;
        self.queued_prompts.clear();
        self.prompt_in_flight = false;
        self.resolve_pending_permissions_locally();
        let code = self.managed.kill_and_wait().and_then(|s| s.code());
        self.emit(Event::Status(Status::Exited));
        self.emit(Event::Exited { code, error: None });
    }

    fn resolve_pending_permissions_locally(&mut self) {
        let pending: Vec<Arc<str>> = self.pending_permissions.drain().map(|(id, _)| id).collect();
        for approval_id in pending {
            self.emit(Event::ApprovalResolved { id: approval_id });
        }
    }

    fn handle_eof(&mut self) {
        if self.exited {
            return;
        }
        self.exited = true;
        self.stdin_tx = None;
        self.queued_prompts.clear();
        let in_flight = self.prompt_in_flight;
        self.prompt_in_flight = false;
        self.resolve_pending_permissions_locally();
        let status = self.managed.wait().ok();
        let code = status.and_then(|s| s.code());
        let error = if !status.is_some_and(|s| s.success()) {
            Some(format_exit_error(&self.agent.name, status))
        } else if in_flight {
            Some(format!("{} closed the connection mid-turn", self.agent.name))
        } else if self.session_id.is_none() {
            Some(format!("{} closed the connection before the session started", self.agent.name))
        } else {
            None
        };
        if let Some(err) = error {
            let notice_id = self.next_item_id("err");
            self.emit(Event::ItemAdded(Item::Notice { id: notice_id, level: NoticeLevel::Error, text: err.clone() }));
            self.emit(Event::Status(Status::Failed(err.as_str().into())));
            self.emit(Event::Exited { code, error: Some(err) });
        } else {
            self.emit(Event::Status(Status::Exited));
            self.emit(Event::Exited { code, error: None });
        }
    }

    fn fail_and_exit(&mut self, error: String) {
        if self.exited {
            return;
        }
        self.exited = true;
        self.stdin_tx = None;
        self.queued_prompts.clear();
        self.prompt_in_flight = false;
        self.resolve_pending_permissions_locally();
        let notice_id = self.next_item_id("err");
        self.emit(Event::ItemAdded(Item::Notice { id: notice_id, level: NoticeLevel::Error, text: error.clone() }));
        self.emit(Event::Status(Status::Failed(error.as_str().into())));
        let code = self.managed.kill_and_wait().and_then(|s| s.code());
        self.emit(Event::Exited { code, error: Some(error) });
    }

    fn handle_command(&mut self, command: Command) {
        match command {
            Command::Prompt { text, attachments } | Command::Steer { text, attachments } => {
                if self.session_id.is_some() && !self.prompt_in_flight {
                    self.dispatch_prompt(text, attachments);
                } else {
                    self.queued_prompts.push_back((text, attachments));
                }
            }
            Command::Cancel => {
                self.queued_prompts.clear();
                let pending: Vec<(Arc<str>, Value)> = self.pending_permissions.drain().collect();
                for (approval_id, req_id) in pending {
                    let response = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "outcome": {
                                "outcome": "cancelled",
                            }
                        }
                    });
                    let _ = self.write_json(&response);
                    self.emit(Event::ApprovalResolved { id: approval_id });
                }
                if let Some(sid) = self.session_id.clone() {
                    let _ = self.send_notification("session/cancel", json!({ "sessionId": sid }));
                }
            }
            Command::SetApprovalMode { mode } => {
                self.auto_approve = matches!(mode.as_deref(), Some("yolo"));
                self.emit(Event::ApprovalMode(mode));
            }
            Command::SetModel { model } => {
                let bare = parse_model_selector(&model)
                    .and_then(|(_, sub)| sub)
                    .or_else(|| (!model.starts_with(MODEL_PREFIX)).then_some(model.as_ref()));
                if let Some(bare) = bare.filter(|m| !m.is_empty()) {
                    if let Some(sid) = self.session_id.clone() {
                        let _ = self.send_request("session/set_model", json!({ "sessionId": sid, "modelId": bare }), RequestKind::SetModel);
                    } else {
                        self.pending_model = Some(bare.to_owned());
                    }
                }
            }
            Command::Respond { approval, option } => {
                if let Some(req_id) = self.pending_permissions.remove(&approval) {
                    let response = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "outcome": {
                                "outcome": "selected",
                                "optionId": option.as_ref(),
                            }
                        }
                    });
                    let _ = self.write_json(&response);
                    self.emit(Event::ApprovalResolved { id: approval });
                    if self.pending_permissions.is_empty() && self.prompt_in_flight {
                        self.emit(Event::Status(Status::Working));
                    }
                }
            }
            Command::Close => {}
            _ => {}
        }
    }

    fn dispatch_prompt(&mut self, text: String, attachments: Vec<Attachment>) {
        let Some(sid) = self.session_id.clone() else {
            self.queued_prompts.push_back((text, attachments));
            return;
        };
        self.current_assistant = None;
        self.current_thinking = None;
        self.prompt_in_flight = true;

        let user_id = self.next_item_id("user");
        self.emit(Event::ItemAdded(Item::User { id: user_id, text: text.clone(), attachments: attachments.clone() }));
        self.emit(Event::Status(Status::Working));

        let prompt_blocks = build_prompt_blocks(&text, &attachments);
        if let Err(err) = self.send_request("session/prompt", json!({ "sessionId": sid, "prompt": prompt_blocks }), RequestKind::Prompt) {
            self.prompt_in_flight = false;
            let notice_id = self.next_item_id("err");
            let msg = format!("Sending prompt to {} failed: {err:#}", self.agent.name);
            self.emit(Event::ItemAdded(Item::Notice { id: notice_id, level: NoticeLevel::Error, text: msg.clone() }));
            self.emit(Event::Status(Status::Failed(msg.into())));
        }
    }

    fn handle_message(&mut self, msg: Value) {
        let has_method = msg.get("method").and_then(Value::as_str).is_some();
        let has_id = msg.get("id").is_some();

        if has_method && has_id {
            self.handle_server_request(msg);
        } else if has_method {
            self.handle_notification(msg);
        } else if has_id {
            self.handle_response(msg);
        }
    }

    fn handle_response(&mut self, msg: Value) {
        let Some(id) = msg.get("id").and_then(Value::as_u64) else { return };
        let Some(kind) = self.pending_requests.remove(&id) else { return };
        if let Some(error) = msg.get("error") {
            let code = error.get("code").and_then(Value::as_i64);
            let message = error.get("message").and_then(Value::as_str).unwrap_or("ACP error");
            let message = match kind {
                RequestKind::SetModel => message.to_owned(),
                _ => with_sign_in_hint(&self.agent, code, message),
            };
            match kind {
                RequestKind::Initialize | RequestKind::NewSession => {
                    self.fail_and_exit(format!("{} error: {message}", self.agent.name));
                }
                RequestKind::Prompt => {
                    self.prompt_in_flight = false;
                    let notice_id = self.next_item_id("err");
                    self.emit(Event::ItemAdded(Item::Notice { id: notice_id, level: NoticeLevel::Error, text: message.clone() }));
                    self.emit(Event::Status(Status::Failed(message.into())));
                    self.flush_queued();
                }
                RequestKind::SetModel => {
                    let notice_id = self.next_item_id("warn");
                    self.emit(Event::ItemAdded(Item::Notice { id: notice_id, level: NoticeLevel::Warning, text: message }));
                }
            }
            return;
        }
        let result = msg.get("result").cloned().unwrap_or(Value::Null);
        match kind {
            RequestKind::Initialize => {
                let cwd = self.options.cwd.to_string_lossy().into_owned();
                if let Err(err) = self.send_request("session/new", json!({ "cwd": cwd, "mcpServers": [] }), RequestKind::NewSession) {
                    self.fail_and_exit(format!("ACP session/new failed: {err:#}"));
                }
            }
            RequestKind::NewSession => {
                let Some(sid) = result.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned) else {
                    self.fail_and_exit(format!("{} returned no sessionId", self.agent.name));
                    return;
                };
                // Keep the ACP session id internal to `Runner`: Dove's
                // `Event::SessionId` feeds Flock's `dove.db` restore path.
                self.session_id = Some(sid.clone());
                if let Some((current, available)) = parse_acp_models(&result, &self.agent.id) {
                    self.emit(Event::Models { current, available });
                }
                if let Some(model) = self.pending_model.take() {
                    let _ = self.send_request("session/set_model", json!({ "sessionId": sid, "modelId": model }), RequestKind::SetModel);
                }
                self.emit(Event::Status(Status::Idle));
                self.flush_queued();
            }
            RequestKind::Prompt => {
                self.prompt_in_flight = false;
                self.current_assistant = None;
                self.current_thinking = None;
                if let Some(usage) = parse_acp_usage(result.get("usage")) {
                    self.emit(Event::Usage(usage));
                }
                let cancelled = result.get("stopReason").or_else(|| result.get("stop_reason")).and_then(Value::as_str) == Some("cancelled");
                self.emit(Event::Status(if cancelled { Status::Idle } else { Status::Done }));
                self.flush_queued();
            }
            RequestKind::SetModel => {}
        }
    }

    fn flush_queued(&mut self) {
        if !self.prompt_in_flight
            && self.session_id.is_some()
            && let Some((text, attachments)) = self.queued_prompts.pop_front()
        {
            self.dispatch_prompt(text, attachments);
        }
    }

    fn handle_notification(&mut self, msg: Value) {
        let Some(method) = msg.get("method").and_then(Value::as_str) else { return };
        if method != "session/update" {
            return;
        }
        let Some(update) = msg.get("params").and_then(|p| p.get("update")) else { return };
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else { return };
        match kind {
            "agent_message_chunk" => {
                if let Some(text) = extract_chunk_text(update)
                    && !text.is_empty()
                {
                    self.current_thinking = None;
                    match &self.current_assistant {
                        Some(id) => self.emit(Event::TextDelta { id: id.clone(), delta: text }),
                        None => {
                            let id = self.next_item_id("asst");
                            self.current_assistant = Some(id.clone());
                            self.emit(Event::ItemAdded(Item::Assistant { id, text }));
                        }
                    }
                }
            }
            "agent_thought_chunk" => {
                if let Some(text) = extract_chunk_text(update)
                    && !text.is_empty()
                {
                    match &self.current_thinking {
                        Some(id) => self.emit(Event::TextDelta { id: id.clone(), delta: text }),
                        None => {
                            let id = self.next_item_id("think");
                            self.current_thinking = Some(id.clone());
                            self.emit(Event::ItemAdded(Item::Thinking { id, text }));
                        }
                    }
                }
            }
            "tool_call" | "tool_call_update" => {
                self.current_assistant = None;
                self.current_thinking = None;
                self.apply_tool_update(update);
            }
            "plan" => {
                let entries = parse_plan_entries(update);
                if let Some(id) = self.plan_id.clone() {
                    self.emit(Event::ItemUpdated(Item::Plan { id, entries }));
                } else {
                    let id = self.next_item_id("plan");
                    self.plan_id = Some(id.clone());
                    self.emit(Event::ItemAdded(Item::Plan { id, entries }));
                }
            }
            "session_info_update" => {
                if let Some(title) = update.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    self.emit(Event::Title(title.to_owned()));
                }
            }
            _ => {}
        }
    }

    fn apply_tool_update(&mut self, update: &Value) {
        let Some(call_id) = update.get("toolCallId").and_then(Value::as_str).filter(|s| !s.is_empty()) else { return };
        let existed = self.tools.contains_key(call_id);
        let call = self.tools.entry(call_id.to_owned()).or_insert_with(|| ToolCall {
            id: format!("acp-tool-{call_id}").into(),
            kind: ToolKind::Other,
            title: call_id.to_owned(),
            status: ToolStatus::Pending,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        });
        if let Some(title) = update.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            call.title = title.to_owned();
        }
        if let Some(kind) = update.get("kind").and_then(Value::as_str) {
            call.kind = parse_tool_kind(kind);
        }
        if let Some(status) = update.get("status").and_then(Value::as_str) {
            call.status = parse_tool_status(status);
        }
        if let Some(input) = update.get("rawInput")
            && !input.is_null()
        {
            call.input = Some(input.clone());
        }
        if let Some(locations) = update.get("locations").and_then(Value::as_array) {
            let parsed: Vec<PathBuf> = locations.iter().filter_map(|loc| loc.get("path").and_then(Value::as_str).map(agent_path)).collect();
            if !parsed.is_empty() {
                call.locations = parsed;
            }
        }
        if let Some(content) = update.get("content").and_then(Value::as_array) {
            let mut text_parts = Vec::new();
            for item in content {
                match item.get("type").and_then(Value::as_str) {
                    Some("diff") => {
                        if let (Some(path), Some(new_text)) =
                            (item.get("path").and_then(Value::as_str), item.get("newText").and_then(Value::as_str))
                        {
                            call.diff = Some(Diff {
                                path: agent_path(path),
                                old_text: item.get("oldText").and_then(Value::as_str).map(str::to_owned),
                                new_text: new_text.to_owned(),
                            });
                        }
                    }
                    Some("content") => {
                        if let Some(text) = item.get("content").and_then(|c| c.get("text")).and_then(Value::as_str) {
                            text_parts.push(text.to_owned());
                        }
                    }
                    Some("text") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            text_parts.push(text.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            if !text_parts.is_empty() {
                call.output = text_parts.join("\n");
            }
        } else if let Some(raw_out) = update.get("rawOutput")
            && !raw_out.is_null()
        {
            call.output = match raw_out.as_str() {
                Some(text) => text.to_owned(),
                None => raw_out.to_string(),
            };
        }
        let snapshot = call.clone();
        if existed {
            self.emit(Event::ItemUpdated(Item::Tool(snapshot)));
        } else {
            self.emit(Event::ItemAdded(Item::Tool(snapshot)));
        }
    }

    fn handle_server_request(&mut self, msg: Value) {
        let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "session/request_permission" => {
                let parsed_options = parse_approval_options_raw(&params);
                if self.auto_approve
                    && let Some(chosen) =
                        parsed_options.iter().find(|opt| matches!(opt.kind, ApprovalKind::AllowOnce | ApprovalKind::AllowAlways))
                {
                    let _ = self.write_json(&json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "outcome": {
                                "outcome": "selected",
                                "optionId": chosen.id.as_ref(),
                            }
                        }
                    }));
                    return;
                }
                let options = if parsed_options.is_empty() { default_approval_options() } else { parsed_options };
                let approval_id = self.next_item_id("perm");
                let tool_call = params.get("toolCall");
                let title = tool_call
                    .and_then(|tc| tc.get("title"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Allow tool action?")
                    .to_owned();
                let tool =
                    tool_call.and_then(|tc| tc.get("toolCallId")).and_then(Value::as_str).map(|id| ItemId::from(format!("acp-tool-{id}")));
                let detail = tool_call.and_then(|tc| tc.get("rawInput")).filter(|v| !v.is_null()).map(Value::to_string);
                self.pending_permissions.insert(approval_id.clone(), req_id);
                self.emit(Event::ApprovalRequested(Approval {
                    id: approval_id,
                    title,
                    detail,
                    tool,
                    options,
                    request: None,
                    expires_at: None,
                }));
                self.emit(Event::Status(Status::NeedsYou));
            }
            _ => {
                let _ = self.write_json(&json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32601,
                        "message": format!("Method not supported by Dove ACP client: {method}"),
                    }
                }));
            }
        }
    }
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3f) as usize] as char } else { '=' });
    }
    out
}

fn build_prompt_blocks(text: &str, attachments: &[Attachment]) -> Vec<Value> {
    let mut blocks = Vec::new();
    let mut full_text = text.to_owned();
    for attachment in attachments {
        if attachment.is_image()
            && let Ok(bytes) = std::fs::read(&attachment.path)
        {
            let data = encode_base64(&bytes);
            blocks.push(json!({
                "type": "image",
                "mimeType": attachment.mime.as_ref(),
                "data": data,
            }));
            continue;
        }
        if !full_text.is_empty() {
            full_text.push('\n');
        }
        full_text.push_str(&format!("Attached file: {}", attachment.path.display()));
    }
    blocks.insert(0, json!({ "type": "text", "text": full_text }));
    blocks
}

fn extract_chunk_text(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    if let Some(text) = content.get("text").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    None
}

fn parse_acp_models(result: &Value, agent_id: &str) -> Option<(Option<Arc<str>>, Vec<ModelInfo>)> {
    let models = result.get("models")?;
    let current = models
        .get("currentModelId")
        .or_else(|| models.get("current_model_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|id| Arc::<str>::from(format!("{MODEL_PREFIX}{agent_id}/{id}")));
    let available: Vec<ModelInfo> = models
        .get("availableModels")
        .or_else(|| models.get("available_models"))
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|entry| {
            let id = entry.get("modelId").or_else(|| entry.get("model_id")).and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let name = entry.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(id);
            Some(ModelInfo {
                id: format!("{MODEL_PREFIX}{agent_id}/{id}").into(),
                name: name.into(),
                provider: Some(format!("{MODEL_PREFIX}{agent_id}").into()),
            })
        })
        .collect();
    Some((current, available))
}

fn parse_acp_usage(usage: Option<&Value>) -> Option<Usage> {
    let usage = usage?;
    let u64_field = |camel: &str, snake: &str| usage.get(camel).or_else(|| usage.get(snake)).and_then(Value::as_u64).unwrap_or(0);
    let input_tokens = u64_field("inputTokens", "input_tokens");
    let output_tokens = u64_field("outputTokens", "output_tokens");
    let cache_read_tokens = u64_field("cachedReadTokens", "cached_read_tokens");
    if input_tokens == 0 && output_tokens == 0 && cache_read_tokens == 0 {
        return None;
    }
    Some(Usage { input_tokens, output_tokens, cache_read_tokens, ..Usage::default() })
}

fn parse_tool_kind(kind: &str) -> ToolKind {
    match kind {
        "read" => ToolKind::Read,
        "edit" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "move" => ToolKind::Move,
        "search" => ToolKind::Search,
        "execute" => ToolKind::Execute,
        "fetch" => ToolKind::Fetch,
        "think" => ToolKind::Think,
        _ => ToolKind::Other,
    }
}

fn parse_tool_status(status: &str) -> ToolStatus {
    match status {
        "pending" => ToolStatus::Pending,
        "in_progress" | "running" => ToolStatus::Running,
        "completed" | "done" => ToolStatus::Done,
        "failed" | "error" => ToolStatus::Failed,
        _ => ToolStatus::Running,
    }
}

fn parse_plan_entries(update: &Value) -> Vec<PlanEntry> {
    update
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let text = entry.get("content").and_then(Value::as_str)?.to_owned();
            let status = match entry.get("status").and_then(Value::as_str).unwrap_or("pending") {
                "completed" | "done" => PlanStatus::Done,
                "in_progress" => PlanStatus::InProgress,
                _ => PlanStatus::Pending,
            };
            Some(PlanEntry { text, status })
        })
        .collect()
}

fn format_exit_error(name: &str, status: Option<ExitStatus>) -> String {
    match status.map(ended) {
        Some(Ended::Code(code)) => format!("{name} exited with status {code}"),
        Some(Ended::Signal { number, name: Some(sig) }) => format!("{name} terminated by {sig} (signal {number})"),
        Some(Ended::Signal { number, name: None }) => format!("{name} terminated by signal {number}"),
        Some(Ended::Crash { status, name: Some(crash) }) => format!("{name} crashed ({crash}, 0x{status:08x})"),
        Some(Ended::Crash { status, name: None }) => format!("{name} crashed (0x{status:08x})"),
        Some(Ended::Unknown | Ended::Success) | None => format!("{name} exited unexpectedly"),
    }
}

fn parse_approval_options_raw(params: &Value) -> Vec<ApprovalOption> {
    params
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry.get("optionId").or_else(|| entry.get("option_id")).and_then(Value::as_str)?.into();
            let label = entry.get("name").and_then(Value::as_str).unwrap_or("Allow").to_owned();
            let kind = match entry.get("kind").and_then(Value::as_str).unwrap_or("") {
                "allow_once" => ApprovalKind::AllowOnce,
                "allow_always" => ApprovalKind::AllowAlways,
                "reject_once" => ApprovalKind::RejectOnce,
                "reject_always" => ApprovalKind::RejectAlways,
                _ => ApprovalKind::Choice,
            };
            Some(ApprovalOption { id, label, kind })
        })
        .collect()
}

fn default_approval_options() -> Vec<ApprovalOption> {
    vec![
        ApprovalOption { id: "allow".into(), label: "Allow".into(), kind: ApprovalKind::AllowOnce },
        ApprovalOption { id: "reject".into(), label: "Deny".into(), kind: ApprovalKind::RejectOnce },
    ]
}

#[cfg(test)]
fn recv_event(rx: &smol::channel::Receiver<Event>, timeout: std::time::Duration) -> Option<Event> {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if let Ok(event) = rx.try_recv() {
            return Some(event);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::time::Duration;

    use super::*;

    const MOCK_MODE_FILE: &str = ".mock-acp-mode";

    /// Cross-platform mock ACP child server executed by re-running the test
    /// binary itself (`current_exe`), activated only when `.mock-acp-mode`
    /// exists in `cwd` (a per-test tempdir).
    #[test]
    fn mock_acp_child() {
        let Ok(mode) = std::fs::read_to_string(MOCK_MODE_FILE) else {
            return;
        };
        let mode = mode.trim();
        let mut stdout = io::stdout().lock();
        // End libtest's partial `test acp::tests::mock_acp_child ... ` line so
        // every NDJSON frame starts cleanly on column 0.
        let _ = writeln!(stdout);
        let _ = stdout.flush();

        let mut send = |obj: Value| {
            let line = serde_json::to_string(&obj).unwrap();
            let _ = writeln!(stdout, "{line}");
            let _ = stdout.flush();
        };

        let stdin = io::stdin();
        let mut lines = stdin.lock().lines();
        while let Some(Ok(line)) = lines.next() {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let mid = msg.get("id").cloned();
            match method {
                "initialize" => {
                    if mode == "init_error" {
                        send(json!({
                            "jsonrpc": "2.0",
                            "id": mid,
                            "error": { "code": -32000, "message": "not signed in" }
                        }));
                        std::process::exit(0);
                    }
                    send(json!({
                        "jsonrpc": "2.0",
                        "id": mid,
                        "result": { "protocolVersion": 1, "agentInfo": { "name": "Mock ACP" } }
                    }));
                }
                "session/new" => {
                    send(json!({
                        "jsonrpc": "2.0",
                        "id": mid,
                        "result": {
                            "sessionId": "mock-sess-1",
                            "models": {
                                "currentModelId": "gemini-4-neon-high",
                                "availableModels": [
                                    { "modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)" }
                                ]
                            }
                        }
                    }));
                }
                "session/prompt" => match mode {
                    "full" => {
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "update": { "sessionUpdate": "session_info_update", "title": "Mock Title" }
                            }
                        }));
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "update": {
                                    "sessionUpdate": "tool_call",
                                    "toolCallId": "tc-1",
                                    "title": "Run check",
                                    "kind": "execute",
                                    "status": "pending"
                                }
                            }
                        }));
                        send(json!({
                            "jsonrpc": "2.0",
                            "id": 99,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "toolCall": { "toolCallId": "tc-1", "title": "Run check" },
                                "options": [
                                    { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                    { "optionId": "reject_once", "name": "Deny", "kind": "reject_once" }
                                ]
                            }
                        }));
                        let perm_line = lines.next().unwrap().unwrap();
                        let perm_resp: Value = serde_json::from_str(&perm_line).unwrap();
                        assert_eq!(perm_resp["id"], 99);
                        assert_eq!(perm_resp["result"]["outcome"]["optionId"], "allow_once");
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "update": {
                                    "sessionUpdate": "tool_call_update",
                                    "toolCallId": "tc-1",
                                    "status": "completed",
                                    "rawOutput": "ok"
                                }
                            }
                        }));
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": "Hello " }
                                }
                            }
                        }));
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": "world!" }
                                }
                            }
                        }));
                        send(json!({
                            "jsonrpc": "2.0",
                            "id": mid,
                            "result": { "stopReason": "end_turn", "usage": { "inputTokens": 50, "outputTokens": 12 } }
                        }));
                    }
                    "mid_turn_eof" => {
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": "Partial..." }
                                }
                            }
                        }));
                        // Exit 0 without ever returning a `session/prompt` response.
                        std::process::exit(0);
                    }
                    "cancel_permission" => {
                        let prompt_text = msg["params"]["prompt"][0]["text"].as_str().unwrap_or("");
                        if prompt_text == "queued-should-not-run" {
                            // Signal failure loudly if a cancelled queued prompt ever arrives.
                            send(json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "mock-sess-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": "UNEXPECTED_QUEUED_PROMPT" }
                                    }
                                }
                            }));
                            send(json!({
                                "jsonrpc": "2.0",
                                "id": mid,
                                "result": { "stopReason": "end_turn" }
                            }));
                            continue;
                        }
                        send(json!({
                            "jsonrpc": "2.0",
                            "id": 77,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "toolCall": { "toolCallId": "tc-cancel", "title": "Wait for cancel" },
                                "options": [
                                    { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                    { "optionId": "reject_once", "name": "Deny", "kind": "reject_once" }
                                ]
                            }
                        }));
                        let perm_line = lines.next().unwrap().unwrap();
                        let perm_resp: Value = serde_json::from_str(&perm_line).unwrap();
                        assert_eq!(perm_resp["id"], 77);
                        assert_eq!(perm_resp["result"]["outcome"]["outcome"], "cancelled");
                        send(json!({
                            "jsonrpc": "2.0",
                            "id": mid,
                            "result": { "stopReason": "cancelled" }
                        }));
                    }
                    "auto_approve_unknown" => {
                        send(json!({
                            "jsonrpc": "2.0",
                            "id": 88,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": "mock-sess-1",
                                "toolCall": { "toolCallId": "tc-unk", "title": "Confirm destructive action" },
                                "options": [
                                    { "optionId": "reject_once", "name": "Deny", "kind": "reject_once" },
                                    { "optionId": "custom_choice", "name": "Custom", "kind": "custom" }
                                ]
                            }
                        }));
                        let perm_line = lines.next().unwrap().unwrap();
                        let perm_resp: Value = serde_json::from_str(&perm_line).unwrap();
                        assert_eq!(perm_resp["id"], 88);
                        assert_eq!(perm_resp["result"]["outcome"]["optionId"], "custom_choice");
                        send(json!({
                            "jsonrpc": "2.0",
                            "id": mid,
                            "result": { "stopReason": "end_turn" }
                        }));
                    }
                    _ => std::process::exit(2),
                },
                _ => {}
            }
        }
        std::process::exit(0);
    }

    fn start_mock(mode: &str) -> (tempfile::TempDir, Session) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MOCK_MODE_FILE), mode).unwrap();
        let agent = AcpAgent {
            id: ANTIGRAVITY_ID.into(),
            name: "Antigravity CLI".into(),
            description: "Test ACP agent".into(),
            program: std::env::current_exe().unwrap(),
            args: vec!["acp::tests::mock_acp_child".into(), "--exact".into(), "--nocapture".into()],
        };
        let session = start(&agent, StartOptions { cwd: dir.path().to_path_buf(), model: None, resume: None, flow: None }).unwrap();
        (dir, session)
    }

    fn wait_until_idle(events: &smol::channel::Receiver<Event>) -> (bool, bool, bool) {
        let mut saw_models = false;
        let mut saw_session_id = false;
        let mut idle = false;
        while let Some(ev) = recv_event(events, Duration::from_secs(10)) {
            match ev {
                Event::SessionId(_) => saw_session_id = true,
                Event::Models { available, .. } if available.len() == 1 => saw_models = true,
                Event::Status(Status::Idle) => {
                    idle = true;
                    break;
                }
                _ => {}
            }
        }
        (idle, saw_models, saw_session_id)
    }

    #[test]
    fn model_selectors_split_agent_and_optional_model() {
        assert_eq!(parse_model_selector("acp/antigravity"), Some(("antigravity", None)));
        assert_eq!(parse_model_selector("acp/antigravity/gemini-4-neon-high"), Some(("antigravity", Some("gemini-4-neon-high"))));
        assert_eq!(parse_model_selector("acp/"), None);
        assert_eq!(parse_model_selector("anthropic/claude-opus-5-5"), None);
    }

    #[test]
    fn parses_acp_models_usage_and_plan_updates() {
        let session_result = json!({
            "sessionId": "s-1",
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    {"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"},
                    {"modelId": "gemini-4-carbon-medium", "name": "Gemini 4 Carbon (Medium)"}
                ]
            }
        });
        let (current, available) = parse_acp_models(&session_result, ANTIGRAVITY_ID).unwrap();
        assert_eq!(current.as_deref(), Some("acp/antigravity/gemini-4-neon-high"));
        assert_eq!(available.len(), 2);
        assert_eq!(available[0].id.as_ref(), "acp/antigravity/gemini-4-neon-high");
        assert_eq!(available[1].name.as_ref(), "Gemini 4 Carbon (Medium)");

        let usage = parse_acp_usage(Some(&json!({"inputTokens": 120, "outputTokens": 34, "cachedReadTokens": 10}))).unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens, usage.cache_read_tokens), (120, 34, 10));

        let plan = parse_plan_entries(&json!({
            "entries": [
                {"content": "Inspect code", "status": "completed"},
                {"content": "Run tests", "status": "in_progress"}
            ]
        }));
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].status, PlanStatus::Done);
        assert_eq!(plan[1].status, PlanStatus::InProgress);
    }

    #[test]
    fn agent_paths_drop_the_slash_before_a_windows_drive() {
        assert_eq!(agent_path("/C:/Users/me/proj/a.txt"), PathBuf::from("C:/Users/me/proj/a.txt"));
        assert_eq!(agent_path("/d:\\work\\a.txt"), PathBuf::from("d:\\work\\a.txt"));
        assert_eq!(agent_path("C:\\Users\\me\\a.txt"), PathBuf::from("C:\\Users\\me\\a.txt"));
        assert_eq!(agent_path("/home/me/a.txt"), PathBuf::from("/home/me/a.txt"));
        assert_eq!(agent_path("/C:"), PathBuf::from("/C:"));
    }

    #[test]
    fn sign_in_errors_say_how_to_sign_in() {
        let agent = AcpAgent {
            id: ANTIGRAVITY_ID.into(),
            name: "Antigravity CLI".into(),
            description: "".into(),
            program: PathBuf::from("agy.exe"),
            args: Vec::new(),
        };
        let hinted = with_sign_in_hint(&agent, Some(AUTH_REQUIRED), "Authentication required");
        assert_eq!(hinted, "Authentication required. Run `agy` in a terminal once to sign in, then start a new task.");
        assert!(with_sign_in_hint(&agent, Some(-32603), "not signed in").contains("Run `agy`"));
        assert_eq!(with_sign_in_hint(&agent, Some(-32603), "quota exceeded"), "quota exceeded");
    }

    #[cfg(windows)]
    #[test]
    fn windows_candidates_start_with_the_official_install_folder() {
        let first = agy_candidate_paths().into_iter().next().expect("LOCALAPPDATA is set on Windows");
        assert!(first.ends_with("agy\\bin\\agy.exe"), "{}", first.display());
    }

    #[test]
    fn bounded_line_reader_handles_non_utf8_and_oversized_lines() {
        let mut input = Vec::new();
        input.extend_from_slice(b"first\r\n");
        input.extend_from_slice(b"\n");
        input.extend_from_slice(b"bad \xff\xfe utf8\n");
        input.extend_from_slice(&[b'x'; 40]);
        input.push(b'\n');
        input.extend_from_slice(b"after");
        let mut reader = BufReader::with_capacity(8, Cursor::new(input));

        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), Some(BoundedLine::Line("first".into())));
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), Some(BoundedLine::Line(String::new())));
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), Some(BoundedLine::Line("bad \u{FFFD}\u{FFFD} utf8".into())));
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), Some(BoundedLine::TooLong { total_bytes: 40 }));
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), Some(BoundedLine::Line("after".into())));
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), None);
    }

    #[test]
    fn mock_acp_server_runs_full_turn_with_streaming_tool_and_permission() {
        let (_dir, session) = start_mock("full");
        let events = session.events();

        let (idle, saw_models, saw_session_id) = wait_until_idle(&events);
        assert!(idle && saw_models, "expected Idle and Models from ACP session/new");
        assert!(!saw_session_id, "ACP session id must remain internal and not emit Event::SessionId");

        session.send(Command::Prompt { text: "Hi".into(), attachments: Vec::new() }).unwrap();

        let mut text = String::new();
        let mut title = None;
        let mut saw_tool_done = false;
        let mut saw_done = false;
        while let Some(ev) = recv_event(&events, Duration::from_secs(10)) {
            match ev {
                Event::ApprovalRequested(approval) => {
                    session.send(Command::Respond { approval: approval.id, option: "allow_once".into() }).unwrap();
                }
                Event::Title(t) => title = Some(t),
                Event::ItemAdded(Item::Assistant { text: t, .. }) => text.push_str(&t),
                Event::TextDelta { delta, .. } => text.push_str(&delta),
                Event::ItemUpdated(Item::Tool(call)) if call.status == ToolStatus::Done && call.output == "ok" => {
                    saw_tool_done = true;
                }
                Event::Status(Status::Done) => {
                    saw_done = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_done);
        assert!(saw_tool_done);
        assert_eq!(title.as_deref(), Some("Mock Title"));
        assert_eq!(text, "Hello world!");

        session.send(Command::Close).unwrap();
        let mut saw_exited = false;
        while let Some(ev) = recv_event(&events, Duration::from_secs(5)) {
            if let Event::Exited { error, .. } = ev {
                assert!(error.is_none(), "expected clean close, got {error:?}");
                saw_exited = true;
                break;
            }
        }
        assert!(saw_exited);
    }

    #[test]
    fn startup_rpc_failure_is_not_overwritten_by_eof() {
        let (_dir, session) = start_mock("init_error");
        let events = session.events();

        let mut statuses = Vec::new();
        let mut exits = Vec::new();
        while let Some(ev) = recv_event(&events, Duration::from_secs(10)) {
            match ev {
                Event::Status(status) => statuses.push(status),
                Event::Exited { error, .. } => exits.push(error),
                _ => {}
            }
            if !exits.is_empty() && events.is_closed() {
                break;
            }
        }
        // Drain briefly to make sure no trailing LoopMsg::Eof overwrote Status::Failed.
        while let Some(ev) = recv_event(&events, Duration::from_millis(150)) {
            match ev {
                Event::Status(status) => statuses.push(status),
                Event::Exited { error, .. } => exits.push(error),
                _ => {}
            }
        }
        assert!(matches!(statuses.last(), Some(Status::Failed(msg)) if msg.contains("not signed in")), "statuses: {statuses:?}");
        assert!(!statuses.iter().any(|s| matches!(s, Status::Exited)), "EOF must not emit Status::Exited after failure: {statuses:?}");
        assert_eq!(exits.len(), 1, "expected a single Exited event: {exits:?}");
        assert!(exits[0].as_deref().is_some_and(|e| e.contains("not signed in") && e.contains("to sign in")), "exits: {exits:?}");
    }

    #[test]
    fn mid_turn_eof_reports_failure_even_on_zero_exit() {
        let (_dir, session) = start_mock("mid_turn_eof");
        let events = session.events();

        let (idle, _, _) = wait_until_idle(&events);
        assert!(idle);

        session.send(Command::Prompt { text: "Trigger mid-turn EOF".into(), attachments: Vec::new() }).unwrap();

        let mut failed_status = None;
        let mut exit_error = None;
        while let Some(ev) = recv_event(&events, Duration::from_secs(10)) {
            match ev {
                Event::Status(Status::Failed(msg)) => failed_status = Some(msg),
                Event::Exited { error, .. } => {
                    exit_error = error;
                    break;
                }
                _ => {}
            }
        }
        assert!(failed_status.as_deref().is_some_and(|m| m.contains("mid-turn")), "failed_status: {failed_status:?}");
        assert!(exit_error.as_deref().is_some_and(|m| m.contains("mid-turn")), "exit_error: {exit_error:?}");
    }

    #[test]
    fn cancel_during_pending_permission_replies_cancelled_and_clears_queued_prompts() {
        let (_dir, session) = start_mock("cancel_permission");
        let events = session.events();

        let (idle, _, _) = wait_until_idle(&events);
        assert!(idle);

        session.send(Command::Prompt { text: "First prompt".into(), attachments: Vec::new() }).unwrap();

        let approval_id = loop {
            match recv_event(&events, Duration::from_secs(10)) {
                Some(Event::ApprovalRequested(approval)) => break approval.id,
                Some(_) => continue,
                None => panic!("timed out waiting for ApprovalRequested"),
            }
        };

        // Queue a second prompt while blocked on permission, then cancel.
        session.send(Command::Prompt { text: "queued-should-not-run".into(), attachments: Vec::new() }).unwrap();
        session.send(Command::Cancel).unwrap();

        let mut resolved = false;
        let mut back_to_idle = false;
        let mut saw_unexpected = false;
        while let Some(ev) = recv_event(&events, Duration::from_secs(10)) {
            match ev {
                Event::ApprovalResolved { id } if id == approval_id => resolved = true,
                Event::ItemAdded(Item::Assistant { text, .. }) if text.contains("UNEXPECTED_QUEUED_PROMPT") => {
                    saw_unexpected = true;
                }
                Event::Status(Status::Idle) => {
                    back_to_idle = true;
                    break;
                }
                _ => {}
            }
        }
        // Confirm no queued prompt starts after returning to Idle.
        while let Some(ev) = recv_event(&events, Duration::from_millis(150)) {
            if let Event::ItemAdded(Item::Assistant { text, .. }) = ev
                && text.contains("UNEXPECTED_QUEUED_PROMPT")
            {
                saw_unexpected = true;
            }
        }
        assert!(resolved, "expected Event::ApprovalResolved on Cancel");
        assert!(back_to_idle, "expected Status::Idle after cancelled turn");
        assert!(!saw_unexpected, "queued prompt should have been cleared on Cancel");

        session.send(Command::Close).unwrap();
    }

    #[test]
    fn auto_approve_surfaces_unknown_or_reject_only_permissions() {
        let (_dir, session) = start_mock("auto_approve_unknown");
        let events = session.events();

        let (idle, _, _) = wait_until_idle(&events);
        assert!(idle);

        session.send(Command::SetApprovalMode { mode: Some("yolo".into()) }).unwrap();
        session.send(Command::Prompt { text: "Run unknown permission".into(), attachments: Vec::new() }).unwrap();

        let mut surfaced = false;
        let mut saw_done = false;
        while let Some(ev) = recv_event(&events, Duration::from_secs(10)) {
            match ev {
                Event::ApprovalRequested(approval) => {
                    surfaced = true;
                    session.send(Command::Respond { approval: approval.id, option: "custom_choice".into() }).unwrap();
                }
                Event::Status(Status::Done) => {
                    saw_done = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(surfaced, "auto_approve must not auto-select reject or unknown options");
        assert!(saw_done);

        session.send(Command::Close).unwrap();
    }
}
