//! `debug`: a real debugger (any Debug Adapter Protocol adapter dove-dap
//! drives: lldb-dap, CodeLLDB, Delve, debugpy, js-debug, netcoredbg) for
//! the agent. One tool with an `op`: start (launch a program, a launch
//! configuration, or attach), breakpoints and exception filters, control
//! (continue, pause, steps, each waiting for the next stop), and reading
//! the paused program (threads, stack, scopes and variables, evaluate,
//! output).
//!
//! A stop says why (the breakpoint, the exception and its message, the
//! step), the top frames, the source around the line and the frame's
//! locals. Waits end at `timeout` with what the program is doing.
//!
//! Inside dove the backend is the Debug panel's own debugger, so the user
//! watches the session the agent drives; the `flock` CLI uses
//! [`standalone::Standalone`].

pub mod backend;
mod card;
mod format;
pub mod standalone;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use dove_agent_model::{DebugState, ToolCard};
use dove_dap::{
    Session,
    protocol::{Scope, StackFrame, Variable},
    session::Granularity,
};
use dove_llm::Json;
use serde_json::json;

pub use self::backend::{Breakpoint, DebugBackend, Snapshot, State, Step, Target};
use super::{Concurrency, HostTool, Tier, ToolCx, ToolOutput, util};

/// How long control ops wait for the program to stop by default.
const DEFAULT_TIMEOUT: f64 = 30.0;
const MAX_TIMEOUT: f64 = 600.0;
/// Frames a stop shows.
const STOP_FRAMES: usize = 8;
/// Locals a stop shows.
const STOP_LOCALS: usize = 20;
/// Rows `vars` shows at most.
const MAX_ROWS: usize = 200;
/// Children of one value shown at most.
const MAX_CHILDREN: usize = 100;
/// Output lines a stop shows (the rest through `output`).
const STOP_OUTPUT: usize = 15;
/// Output lines `output` shows.
const MAX_OUTPUT: usize = 200;

const DESCRIPTION: &str = "Debugs a program with a real debugger (lldb-dap for C/C++/Rust, debugpy, Delve, \
js-debug, netcoredbg). `start` launches `program` with `args` (or a launch.json `config`, or attaches to \
`pid`) and runs to the first stop; set breakpoints first with `break` (`file`, `line`, optional \
`condition`, `hit`, `log`). `continue`, `step_over`/`step_in`/`step_out` and `wait` return at the next stop: \
why, the top frames, the source around the line and the locals. Then `stack`, `threads`, `vars` (a frame's \
variables; `ref` expands a value), `eval` (`expr` in `frame`). `output` reads the program's output, `stop` \
ends it.";

const DESCRIPTION_DOVE: &str = "Debugs a program with dove's debugger, shown to the user in the Debug panel \
(lldb-dap for C/C++/Rust, debugpy, Delve, js-debug, netcoredbg). `start` launches `program` with `args` (or a \
launch.json `config`, or attaches to `pid`; with none of them, what Run runs, built first) and runs to the \
first stop; set breakpoints first with `break` (`file`, `line`, optional `condition`, `hit`, `log`). \
`continue`, `step_over`/`step_in`/`step_out` and `wait` return at the next stop: why, the top frames, the \
source around the line and the locals. Then `stack`, `threads`, `vars` (a frame's variables; `ref` expands a \
value), `eval` (`expr` in `frame`). `output` reads the program's output, `stop` ends it.";

const OPS: &[&str] = &[
    "start", "break", "clear", "breakpoints", "exceptions", "continue", "pause", "step_over", "step_in", "step_out", "wait",
    "threads", "stack", "vars", "eval", "output", "stop",
];

/// The `debug` tool over `backend`; `in_dove` when it is the Debug
/// panel's debugger.
pub fn debug_tool(backend: Arc<dyn DebugBackend>, in_dove: bool) -> Arc<dyn HostTool> {
    Arc::new(DebugTool { backend, in_dove, cursor: Mutex::new(0), tracker: Mutex::default() })
}

/// The `debug` tool with a session of its own (the `flock` CLI).
pub fn standalone_tool() -> Arc<dyn HostTool> {
    debug_tool(Arc::new(standalone::Standalone::new()), false)
}

struct DebugTool {
    backend: Arc<dyn DebugBackend>,
    in_dove: bool,
    /// The output line the agent has read up to.
    cursor: Mutex<u64>,
    /// The session's counts and the card of the latest op.
    tracker: Mutex<card::Tracker>,
}

fn parameters() -> Json {
    json!({
        "type": "object",
        "properties": {
            "op": { "type": "string", "enum": OPS },
            "program": { "type": "string", "description": "start: the executable or script" },
            "args": { "type": "array", "items": { "type": "string" } },
            "config": { "type": "string", "description": "start: a launch.json configuration's name" },
            "pid": { "type": "integer", "description": "start: attach to this process" },
            "stop_on_entry": { "type": "boolean" },
            "file": { "type": "string" },
            "line": { "type": "integer" },
            "condition": { "type": "string" },
            "hit": { "type": "string", "description": "hit count: 5, >= 5, % 2" },
            "log": { "type": "string", "description": "logpoint message, {expr} interpolated" },
            "filters": { "type": "array", "items": { "type": "string" }, "description": "exceptions: the filters to turn on" },
            "instruction": { "type": "boolean", "description": "step one instruction" },
            "thread": { "type": "integer" },
            "frame": { "type": "integer", "description": "index in the stack, 0 = top" },
            "ref": { "type": "integer", "description": "vars: the reference to expand" },
            "depth": { "type": "integer", "description": "vars: levels to expand (1-4); stack: frames" },
            "expr": { "type": "string" },
            "timeout": { "type": "number", "description": "seconds to wait for a stop (default 30)" }
        },
        "required": ["op"],
        "additionalProperties": false
    })
}

impl HostTool for DebugTool {
    fn name(&self) -> &str {
        "debug"
    }

    fn description(&self) -> &str {
        if self.in_dove { DESCRIPTION_DOVE } else { DESCRIPTION }
    }

    fn parameters(&self) -> Json {
        parameters()
    }

    fn tier(&self, args: &Json) -> Tier {
        tier_of(util::str_arg(args, "op").unwrap_or(""), args)
    }

    fn concurrency(&self, args: &Json) -> Concurrency {
        match self.tier(args) {
            Tier::Read => Concurrency::Shared,
            Tier::Write | Tier::Exec => Concurrency::Exclusive,
        }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let op = util::str_arg(&args, "op").unwrap_or("");
        if let Err(text) = self.backend.drive(op, cx.item_id, cx.agent) {
            return util::err(text);
        }
        // The ops that move the session draw its card.
        let carded = matches!(op, "start" | "continue" | "pause" | "step_over" | "step_in" | "step_out" | "wait" | "stop");
        self.tracker().last = None;
        let result = match op {
            "start" => self.start(&args, cx),
            "break" => self.set_breakpoint(&args, cx),
            "clear" => self.clear(&args, cx),
            "breakpoints" => Ok(self.list_breakpoints(cx.cwd)),
            "exceptions" => self.exceptions(&args),
            "continue" => self.resume(&args, cx),
            "pause" => self.pause(cx),
            "step_over" => self.step(Step::Over, &args, cx),
            "step_in" => self.step(Step::In, &args, cx),
            "step_out" => self.step(Step::Out, &args, cx),
            "wait" => self.wait(&args, cx),
            "threads" => self.threads(),
            "stack" => self.stack(&args, cx),
            "vars" => self.vars(&args),
            "eval" => self.eval(&args),
            "output" => Ok(self.output()),
            "stop" => Ok(self.stop()),
            "" => Err("op is required.".to_owned()),
            other => Err(format!("Unknown op \"{other}\"; one of: {}.", OPS.join(", "))),
        };
        let mut output = match result {
            Ok(text) => util::ok(text),
            Err(text) => util::err(text),
        };
        if carded {
            output.details.card = self.tracker().last.take().map(ToolCard::Debug);
        }
        output
    }
}

impl DebugTool {
    fn tracker(&self) -> std::sync::MutexGuard<'_, card::Tracker> {
        self.tracker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Show the session as `state` while the op waits.
    fn stream(&self, state: DebugState, reason: &str, cx: &ToolCx) {
        (cx.card)(ToolCard::Debug(self.tracker().card(state, reason)));
    }
}

/// Registers, globals and statics, and scopes the adapter calls expensive:
/// listed closed, with their reference.
fn is_closed_scope(scope: &Scope) -> bool {
    let name = scope.name.to_ascii_lowercase();
    scope.expensive
        || scope.presentation_hint.as_deref() == Some("registers")
        || name.contains("register")
        || name.contains("global")
        || name.contains("static")
}

/// `frame`'s source: its file, or the code the adapter serves for it
/// (disassembly).
fn source_text(session: &Session, frame: &StackFrame) -> Option<String> {
    let source = frame.source.as_ref()?;
    if let Some(path) = source.file(Path::is_file) {
        std::fs::read(path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    } else if source.has_reference() {
        block(session.source(source)).ok()
    } else {
        None
    }
}

/// Reading is `Read`; breakpoints and exception filters `Write`; running,
/// stepping, evaluating (which can call functions) and stopping `Exec`.
fn tier_of(op: &str, args: &Json) -> Tier {
    match op {
        "breakpoints" | "wait" | "threads" | "stack" | "vars" | "output" => Tier::Read,
        "exceptions" if args.get("filters").is_none_or(Json::is_null) => Tier::Read,
        "break" | "clear" | "exceptions" => Tier::Write,
        _ => Tier::Exec,
    }
}

fn int_arg(args: &Json, key: &str) -> Option<i64> {
    args.get(key).and_then(|value| value.as_i64().or_else(|| value.as_f64().map(|n| n as i64)))
}

fn strings_arg(args: &Json, key: &str) -> Option<Vec<String>> {
    let values = args.get(key)?.as_array()?;
    Some(values.iter().filter_map(|value| value.as_str().map(str::to_owned)).collect())
}

fn optional_str(args: &Json, key: &str) -> Option<String> {
    util::str_arg(args, key).map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn timeout_arg(args: &Json) -> Duration {
    let seconds = util::num_arg(args, "timeout").unwrap_or(DEFAULT_TIMEOUT).clamp(0.0, MAX_TIMEOUT);
    Duration::from_secs_f64(seconds)
}

/// A path the adapter takes: absolute, with this system's separators.
fn resolve_file(cwd: &Path, raw: &str) -> PathBuf {
    let path = util::resolve_path(cwd, raw);
    dove_os::paths::native_separators(&path).into_owned()
}

fn block<T>(future: impl Future<Output = Result<T, dove_dap::client::ClientError>>) -> Result<T, String> {
    smol::block_on(future).map_err(|err| err.to_string())
}

/// The breakpoint's extras: ` if i == 3`, ` hit 5`, ` log "…"`.
fn breakpoint_extras(breakpoint: &Breakpoint) -> String {
    let mut out = String::new();
    if let Some(condition) = &breakpoint.condition {
        out.push_str(&format!(" if {condition}"));
    }
    if let Some(hit) = &breakpoint.hit_condition {
        out.push_str(&format!(" hit {hit}"));
    }
    if let Some(log) = &breakpoint.log_message {
        out.push_str(&format!(" log \"{log}\""));
    }
    if !breakpoint.enabled {
        out.push_str(" (disabled)");
    }
    out
}

fn breakpoint_status(breakpoint: &Breakpoint) -> String {
    match (breakpoint.verified, &breakpoint.message) {
        (None, _) => String::new(),
        (Some(true), _) => " — verified".to_owned(),
        (Some(false), Some(message)) => format!(" — not bound: {message}"),
        (Some(false), None) => " — not bound (no code at this line yet)".to_owned(),
    }
}

/// What the program is doing, in words.
fn describe(state: &State) -> String {
    match state {
        State::Idle => "no session".to_owned(),
        State::Starting(what) => what.clone(),
        State::NeedsAdapter(what) => what.clone(),
        State::Running => "running".to_owned(),
        State::Paused { reason, .. } => format!("paused ({reason})"),
        State::Ended(message) => message.clone(),
    }
}

impl DebugTool {
    fn session(&self) -> Result<(Snapshot, Arc<Session>), String> {
        let snapshot = self.backend.snapshot();
        let session = snapshot.session.clone().ok_or_else(|| match &snapshot.state {
            State::Ended(message) => format!("{message}. `start` a session."),
            State::Starting(what) => format!("The session is still on its way ({what}): `wait`."),
            _ => "No debug session runs: `start` one.".to_owned(),
        })?;
        Ok((snapshot, session))
    }

    /// New output since the agent last read it, at most `max` lines; the
    /// adapter's own startup lines (lldb's banner) only when `all`.
    fn new_output(&self, max: usize, all: bool) -> String {
        let mut cursor = self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut lines, end) = self.backend.output(*cursor);
        *cursor = end;
        if !all {
            lines.retain(|line| !dove_dap::adapter::is_chatter(line));
        }
        if lines.is_empty() {
            return String::new();
        }
        format!("Output:\n{}", format::tail(&lines, max))
    }

    /// Wait for a stop after `before` (any stop when `None`), the end, or
    /// `timeout`.
    fn wait_stop(&self, before: Option<u64>, timeout: Duration, cx: &ToolCx) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let snapshot = self.backend.snapshot();
            match &snapshot.state {
                State::Paused { .. } if before.is_none_or(|before| snapshot.stops > before) => {
                    return self.stop_report(&snapshot, cx.cwd);
                }
                State::Ended(message) => {
                    self.end_card(message);
                    let output = self.new_output(STOP_OUTPUT, true);
                    return Ok(format!("{message}.\n{output}"));
                }
                State::NeedsAdapter(how) => return Err(how.clone()),
                State::Idle => return Err("No debug session runs: `start` one.".to_owned()),
                _ => {}
            }
            let now = Instant::now();
            if cx.abort.is_aborted() || now >= deadline {
                let output = self.new_output(STOP_OUTPUT, false);
                let what = describe(&snapshot.state);
                let state = if matches!(snapshot.state, State::Starting(_)) { DebugState::Starting } else { DebugState::Running };
                let card = self.tracker().card(state, &format!("Still {what}"));
                self.tracker().last = Some(card);
                let waited = if cx.abort.is_aborted() { "Interrupted".to_owned() } else { format!("After {}s", timeout.as_secs_f64().round()) };
                return Ok(format!(
                    "{waited} the program is still {what}: `wait` again, `pause` it, or set a breakpoint.\n{output}"
                ));
            }
            self.backend.wait((deadline - now).min(Duration::from_millis(200)));
        }
    }

    /// Why the program stopped, where, the source there and its locals.
    fn stop_report(&self, snapshot: &Snapshot, cwd: &Path) -> Result<String, String> {
        let State::Paused { thread, reason, text } = &snapshot.state else {
            return Ok(describe(&snapshot.state));
        };
        let session = snapshot.session.clone().ok_or("The session ended.")?;
        let threads = block(session.threads()).unwrap_or_default();
        let thread = thread.or_else(|| threads.first().map(|thread| thread.id)).ok_or("The program has no threads.")?;
        let name = threads.iter().find(|row| row.id == thread).map(|row| row.name.as_str()).unwrap_or("");
        let mut out = format!("Paused: {reason}");
        // lldb says a step's kind ("step over"), which the op already did.
        if let Some(text) = text.as_deref().filter(|text| !text.is_empty() && reason != "step") {
            out.push_str(&format!(" — {}", format::one_line(text)));
        }
        out.push_str(&format!(" (thread {thread}{})\n", if name.is_empty() { String::new() } else { format!(" \"{name}\"") }));
        let mut why = text.as_deref().filter(|text| !text.is_empty() && reason != "step").unwrap_or("").to_owned();
        if reason == "exception"
            && session.capabilities().supports_exception_info_request
            && let Ok(info) = block(session.exception_info(thread))
        {
            let description = info.description.unwrap_or_default();
            let known = text.as_deref().unwrap_or("");
            if !description.is_empty() && !known.contains(description.as_str()) {
                out.push_str(&format!("Exception {}: {}\n", info.exception_id, format::one_line(&description)));
            }
            if !description.is_empty() {
                why = description;
            }
        }
        let (frames, total) = block(session.stack_trace(thread, 20))?;
        let focus = format::focus_frame(&frames, reason);
        for (ix, frame) in frames.iter().take(STOP_FRAMES).enumerate() {
            out.push_str(&format::frame_row(ix, frame, cwd, ix == focus && frames.len() > 1));
            out.push('\n');
        }
        let shown = frames.len().min(STOP_FRAMES);
        let all = total.map_or(frames.len(), |total| (total as usize).max(frames.len()));
        if all > shown {
            out.push_str(&format!("  … {} more frames (`stack`)\n", all - shown));
        }
        if let Some(frame) = frames.get(focus) {
            if let Some(text) = source_text(&session, frame).filter(|_| frame.line > 0) {
                out.push_str(&format::excerpt(&text, frame.line, 3));
            }
            let locals = self.frame_rows(&session, frame, 1, STOP_LOCALS, true);
            if !locals.is_empty() {
                out.push_str(&format!("Locals of #{focus}:\n{locals}"));
            }
        }
        out.push_str(&self.new_output(STOP_OUTPUT, false));
        let mut tracker = self.tracker();
        tracker.stopped(snapshot.stops, reason);
        tracker.last = Some(card::stop_card(&tracker, &session, reason, &why, &frames, focus, cwd));
        Ok(out)
    }

    /// The card of a session that ended with `message`.
    fn end_card(&self, message: &str) {
        let mut tracker = self.tracker();
        tracker.last = Some(tracker.card(DebugState::Ended, message));
    }

    /// The thread an op is about: `thread`, else the stopped one, else the
    /// first.
    fn thread(&self, args: &Json, snapshot: &Snapshot, session: &Session) -> Result<i64, String> {
        if let Some(thread) = int_arg(args, "thread") {
            return Ok(thread);
        }
        if let State::Paused { thread: Some(thread), .. } = &snapshot.state {
            return Ok(*thread);
        }
        block(session.threads())?
            .first()
            .map(|thread| thread.id)
            .ok_or_else(|| "The program has no threads.".to_owned())
    }

    /// The frame an op is about: `frame` (an index), else the one the stop
    /// is about.
    fn frame(&self, args: &Json, snapshot: &Snapshot, session: &Session) -> Result<(i64, usize, StackFrame), String> {
        let State::Paused { reason, .. } = &snapshot.state else {
            return Err(format!("The program is {}: `pause` it (or wait for a breakpoint) first.", describe(&snapshot.state)));
        };
        let thread = self.thread(args, snapshot, session)?;
        let (frames, _) = block(session.stack_trace(thread, 64))?;
        let ix = match int_arg(args, "frame") {
            Some(ix) => usize::try_from(ix).map_err(|_| "frame is an index, 0 for the top frame.".to_owned())?,
            None => format::focus_frame(&frames, reason),
        };
        let frame = frames
            .get(ix)
            .cloned()
            .ok_or_else(|| format!("Thread {thread} has {} frames: frame {ix} isn't one.", frames.len()))?;
        Ok((thread, ix, frame))
    }

    /// `frame`'s scopes as rows: the locals (and arguments) expanded to
    /// `depth`, registers and globals closed with their reference.
    fn frame_rows(&self, session: &Session, frame: &StackFrame, depth: usize, max: usize, locals_only: bool) -> String {
        let Ok(scopes) = block(session.scopes(frame.id)) else { return String::new() };
        let mut rows = Vec::new();
        let mut budget = max;
        let open = scopes.iter().filter(|scope| !is_closed_scope(scope)).count();
        for scope in &scopes {
            if is_closed_scope(scope) {
                if !locals_only {
                    rows.push(format!("{} {{ref {}}}", scope.name, scope.variables_reference));
                }
                continue;
            }
            if !locals_only || open > 1 {
                rows.push(format!("{}:", scope.name));
            }
            self.push_children(session, scope.variables_reference, 0, depth, &mut rows, &mut budget);
        }
        if rows.is_empty() {
            return String::new();
        }
        let mut out = rows.join("\n");
        out.push('\n');
        if budget == 0 {
            out.push_str(if locals_only { "  … (more: `vars`)\n" } else { "  … (more: `vars` with `ref`)\n" });
        }
        out
    }

    /// Rows for `reference`'s children, opened `depth` levels down.
    fn push_children(&self, session: &Session, reference: i64, level: usize, depth: usize, rows: &mut Vec<String>, budget: &mut usize) {
        let variables: Vec<Variable> = match block(session.variables(reference)) {
            Ok(variables) => variables,
            Err(err) => {
                rows.push(format!("{}(could not read: {err})", "  ".repeat(level + 1)));
                return;
            }
        };
        if variables.is_empty() && level == 0 {
            rows.push("  (none)".to_owned());
        }
        for (n, variable) in variables.iter().enumerate() {
            if *budget == 0 {
                return;
            }
            if n == MAX_CHILDREN {
                rows.push(format!("{}… {} more (`vars` with `ref` {reference})", "  ".repeat(level + 1), variables.len() - n));
                return;
            }
            let open = variable.variables_reference > 0 && level + 1 < depth;
            rows.push(format::variable_row(variable, level, open));
            *budget -= 1;
            if open {
                self.push_children(session, variable.variables_reference, level + 1, depth, rows, budget);
            }
        }
    }

    // The ops.

    fn start(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let target = if let Some(pid) = int_arg(args, "pid") {
            Target::Attach(u32::try_from(pid).map_err(|_| "pid is a process id.".to_owned())?)
        } else if let Some(program) = optional_str(args, "program") {
            Target::Program {
                program: resolve_file(cx.cwd, &program),
                args: strings_arg(args, "args").unwrap_or_default(),
                cwd: cx.cwd.to_path_buf(),
                stop_on_entry: util::bool_arg(args, "stop_on_entry").unwrap_or(false),
            }
        } else if let Some(config) = optional_str(args, "config") {
            Target::Config(config)
        } else {
            Target::Default
        };
        *self.cursor.lock().unwrap_or_else(PoisonError::into_inner) = self.backend.output(u64::MAX).1;
        self.tracker().start(&target, self.backend.snapshot().stops);
        self.backend.start(target, cx.cwd)?;
        self.stream(DebugState::Starting, "Starting", cx);
        let mut out = String::new();
        let unbound: Vec<String> = self
            .backend
            .breakpoints()
            .iter()
            .filter(|breakpoint| breakpoint.verified == Some(false))
            .map(|breakpoint| format!("{}:{}", util::display_path(cx.cwd, &breakpoint.path), breakpoint.line))
            .collect();
        let report = self.wait_stop(None, timeout_arg(args), cx)?;
        if !unbound.is_empty() {
            out.push_str(&format!("Not bound (no code there, or not built with debug info): {}\n", unbound.join(", ")));
        }
        out.push_str(&report);
        Ok(out)
    }

    fn set_breakpoint(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let file = optional_str(args, "file").ok_or("break needs `file` and `line`.")?;
        let line = int_arg(args, "line").filter(|line| *line > 0).ok_or("break needs a `line` (1-based).")?;
        let path = resolve_file(cx.cwd, &file);
        if !path.is_file() {
            return Err(format!("{} isn't a file.", util::display_path(cx.cwd, &path)));
        }
        let breakpoint = Breakpoint {
            path: path.clone(),
            line: line as u32,
            condition: optional_str(args, "condition"),
            hit_condition: optional_str(args, "hit"),
            log_message: optional_str(args, "log"),
            enabled: true,
            verified: None,
            message: None,
        };
        let extras = breakpoint_extras(&breakpoint);
        self.backend.set_breakpoint(breakpoint)?;
        let live = self.backend.snapshot().session.is_some();
        // dove sets it in the background: wait a moment for the adapter.
        let deadline = Instant::now() + Duration::from_secs(3);
        let found = loop {
            let found = self
                .backend
                .breakpoints()
                .into_iter()
                .find(|breakpoint| breakpoint.line == line as u32 && standalone::same_file(&breakpoint.path, &path));
            let settled = found.as_ref().is_some_and(|breakpoint| breakpoint.verified.is_some());
            if !live || settled || Instant::now() >= deadline {
                break found;
            }
            self.backend.wait(Duration::from_millis(100));
        };
        let place = format!("{}:{line}", util::display_path(cx.cwd, &path));
        let status = match &found {
            Some(breakpoint) if breakpoint.verified.is_some() => breakpoint_status(breakpoint),
            _ if live => " — the adapter hasn't answered yet".to_owned(),
            _ => " (set when the session starts)".to_owned(),
        };
        Ok(format!("Breakpoint at {place}{extras}{status}."))
    }

    fn clear(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let path = optional_str(args, "file").map(|file| resolve_file(cx.cwd, &file));
        let line = int_arg(args, "line").map(|line| line as u32);
        if path.is_none() && line.is_some() {
            return Err("clear with a `line` needs its `file`.".to_owned());
        }
        let removed = self.backend.clear_breakpoints(path.as_deref(), line);
        let left = self.backend.breakpoints().len();
        Ok(format!("Removed {removed} breakpoint{}; {left} left.", if removed == 1 { "" } else { "s" }))
    }

    fn list_breakpoints(&self, cwd: &Path) -> String {
        let breakpoints = self.backend.breakpoints();
        if breakpoints.is_empty() {
            return "No breakpoints.".to_owned();
        }
        breakpoints
            .iter()
            .map(|breakpoint| {
                format!(
                    "{}:{}{}{}",
                    util::display_path(cwd, &breakpoint.path),
                    breakpoint.line,
                    breakpoint_extras(breakpoint),
                    breakpoint_status(breakpoint)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn exceptions(&self, args: &Json) -> Result<String, String> {
        let known = self.backend.exception_filters();
        if let Some(filters) = strings_arg(args, "filters") {
            if !known.is_empty() {
                let unknown: Vec<&String> = filters
                    .iter()
                    .filter(|filter| !known.iter().any(|(known, _)| &known.filter == *filter))
                    .collect();
                if !unknown.is_empty() {
                    let names: Vec<&str> = known.iter().map(|(filter, _)| filter.filter.as_str()).collect();
                    return Err(format!(
                        "Unknown filter {}; this adapter has: {}.",
                        unknown.iter().map(|name| name.as_str()).collect::<Vec<_>>().join(", "),
                        names.join(", ")
                    ));
                }
            }
            self.backend.set_exception_filters(&filters)?;
            if known.is_empty() {
                return Ok(format!(
                    "These filters apply from the next session: {} (the adapter names its filters once a session runs).",
                    if filters.is_empty() { "none".to_owned() } else { filters.join(", ") }
                ));
            }
        }
        let filters = self.backend.exception_filters();
        if filters.is_empty() {
            return Ok("No exception filters yet: the adapter names them once a session runs.".to_owned());
        }
        Ok(filters
            .iter()
            .map(|(filter, on)| format!("[{}] {}: {}", if *on { "on" } else { "off" }, filter.filter, filter.label))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn resume(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let snapshot = self.backend.snapshot();
        if !matches!(snapshot.state, State::Paused { .. }) {
            return Err(format!("The program is {}: nothing to continue.", describe(&snapshot.state)));
        }
        self.backend.resume()?;
        self.stream(DebugState::Running, "Running", cx);
        self.wait_stop(Some(snapshot.stops), timeout_arg(args), cx)
    }

    fn pause(&self, cx: &ToolCx) -> Result<String, String> {
        let snapshot = self.backend.snapshot();
        if matches!(snapshot.state, State::Paused { .. }) {
            return self.stop_report(&snapshot, cx.cwd);
        }
        self.backend.pause()?;
        self.wait_stop(Some(snapshot.stops), Duration::from_secs(10), cx)
    }

    fn step(&self, step: Step, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let (snapshot, session) = self.session()?;
        if !matches!(snapshot.state, State::Paused { .. }) {
            return Err(format!("The program is {}: it steps only while paused.", describe(&snapshot.state)));
        }
        let thread = self.thread(args, &snapshot, &session)?;
        // In code shown as its disassembly each line is an instruction.
        let instruction = util::bool_arg(args, "instruction").unwrap_or(false)
            || block(session.stack_trace(thread, 1))
                .ok()
                .and_then(|(frames, _)| frames.first().map(format::is_disassembly))
                .unwrap_or(false);
        let granularity = if instruction { Granularity::Instruction } else { Granularity::Line };
        self.backend.step(step, Some(thread), granularity)?;
        self.tracker().stepped();
        self.wait_stop(Some(snapshot.stops), timeout_arg(args), cx)
    }

    fn wait(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let snapshot = self.backend.snapshot();
        match &snapshot.state {
            State::Paused { .. } => self.stop_report(&snapshot, cx.cwd),
            State::Idle => Err("No debug session runs: `start` one.".to_owned()),
            State::Ended(message) => {
                self.end_card(message);
                Ok(format!("{message}.\n{}", self.new_output(STOP_OUTPUT, true)))
            }
            _ => self.wait_stop(Some(snapshot.stops), timeout_arg(args), cx),
        }
    }

    fn threads(&self) -> Result<String, String> {
        let (snapshot, session) = self.session()?;
        let stopped = match &snapshot.state {
            State::Paused { thread, .. } => *thread,
            _ => None,
        };
        let threads = block(session.threads())?;
        if threads.is_empty() {
            return Ok("No threads.".to_owned());
        }
        Ok(threads
            .iter()
            .map(|thread| {
                let mark = if Some(thread.id) == stopped { " (stopped here)" } else { "" };
                format!("{} {}{mark}", thread.id, thread.name)
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn stack(&self, args: &Json, cx: &ToolCx) -> Result<String, String> {
        let (snapshot, session) = self.session()?;
        let State::Paused { reason, .. } = &snapshot.state else {
            return Err(format!("The program is {}: `pause` it first.", describe(&snapshot.state)));
        };
        let thread = self.thread(args, &snapshot, &session)?;
        let levels = int_arg(args, "depth").unwrap_or(30).clamp(1, 200) as u32;
        let (frames, total) = block(session.stack_trace(thread, levels))?;
        let focus = format::focus_frame(&frames, reason);
        let mut out = format!("Thread {thread}:\n");
        for (ix, frame) in frames.iter().enumerate() {
            out.push_str(&format::frame_row(ix, frame, cx.cwd, ix == focus));
            out.push('\n');
        }
        if let Some(total) = total.filter(|total| *total as usize > frames.len()) {
            out.push_str(&format!("  … {} more frames (`depth` for more)\n", total as usize - frames.len()));
        }
        Ok(out)
    }

    fn vars(&self, args: &Json) -> Result<String, String> {
        let (snapshot, session) = self.session()?;
        let depth = int_arg(args, "depth").unwrap_or(1).clamp(1, 4) as usize;
        if let Some(reference) = int_arg(args, "ref") {
            if !matches!(snapshot.state, State::Paused { .. }) {
                return Err("References are read while the program is paused; it runs.".to_owned());
            }
            let mut rows = Vec::new();
            let mut budget = MAX_ROWS;
            self.push_children(&session, reference, 0, depth, &mut rows, &mut budget);
            if budget == 0 {
                rows.push("  … (cut: ask for less `depth`)".to_owned());
            }
            return Ok(rows.join("\n"));
        }
        let (thread, ix, frame) = self.frame(args, &snapshot, &session)?;
        self.backend.show(thread, ix);
        let rows = self.frame_rows(&session, &frame, depth, MAX_ROWS, false);
        Ok(format!("#{ix} {} (thread {thread}):\n{rows}", frame.name))
    }

    fn eval(&self, args: &Json) -> Result<String, String> {
        let expression = optional_str(args, "expr").ok_or("eval needs `expr`.")?;
        let (snapshot, session) = self.session()?;
        let paused = matches!(snapshot.state, State::Paused { .. });
        let frame = if paused { Some(self.frame(args, &snapshot, &session)?) } else { None };
        // lldb runs a backquoted line as its own command in the console's
        // context; everything else is an expression.
        let context = if expression.starts_with('`') { "repl" } else { "watch" };
        let value = block(session.evaluate(&expression, frame.as_ref().map(|(_, _, frame)| frame.id), context))?;
        self.tracker().evaluated();
        if let Some((thread, ix, _)) = &frame {
            // It may have changed state (a call, an assignment).
            self.backend.show(*thread, *ix);
        }
        let mut out = format::one_line(&value.result);
        if let Some(kind) = value.type_.as_deref().filter(|kind| !kind.is_empty()) {
            out.push_str(&format!(" ({kind})"));
        }
        if value.variables_reference > 0 {
            out.push_str(&format!(" {{ref {}}}", value.variables_reference));
            let mut rows = Vec::new();
            let mut budget = 30;
            self.push_children(&session, value.variables_reference, 0, 1, &mut rows, &mut budget);
            if !rows.is_empty() {
                out.push('\n');
                out.push_str(&rows.join("\n"));
            }
        }
        Ok(out)
    }

    fn output(&self) -> String {
        let text = self.new_output(MAX_OUTPUT, true);
        if text.is_empty() { "No new output.".to_owned() } else { text }
    }

    fn stop(&self) -> String {
        let snapshot = self.backend.snapshot();
        if matches!(snapshot.state, State::Idle | State::Ended(_)) {
            return format!("Nothing to stop ({}).", describe(&snapshot.state));
        }
        self.backend.stop();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(self.backend.snapshot().state, State::Idle | State::Ended(_)) && Instant::now() < deadline {
            self.backend.wait(Duration::from_millis(100));
        }
        self.end_card("Stopped debugging");
        format!("Stopped debugging.\n{}", self.new_output(STOP_OUTPUT, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ops_declare_their_tiers() {
        let args = json!({});
        for op in ["breakpoints", "wait", "threads", "stack", "vars", "output", "exceptions"] {
            assert_eq!(tier_of(op, &args), Tier::Read, "{op}");
        }
        assert_eq!(tier_of("exceptions", &json!({ "filters": ["cpp_throw"] })), Tier::Write);
        assert_eq!(tier_of("break", &args), Tier::Write);
        assert_eq!(tier_of("clear", &args), Tier::Write);
        for op in ["start", "continue", "pause", "step_over", "step_in", "step_out", "eval", "stop", "bogus"] {
            assert_eq!(tier_of(op, &args), Tier::Exec, "{op}");
        }
    }

    #[test]
    fn the_schema_stays_small() {
        let tool = standalone_tool();
        let size = tool.name().len() + tool.description().len() + tool.parameters().to_string().len();
        // About 4 characters a token: well under the 1.5k tokens a tool
        // may take before it must be deferred.
        assert!(size / 4 < 900, "{} tokens", size / 4);
        let ops = tool.parameters()["properties"]["op"]["enum"].as_array().unwrap().len();
        assert_eq!(ops, OPS.len());
    }

    #[test]
    fn breakpoints_read_as_set() {
        let breakpoint = Breakpoint {
            path: PathBuf::from("main.cpp"),
            line: 3,
            condition: Some("i == 2".into()),
            hit_condition: Some(">= 2".into()),
            log_message: None,
            enabled: true,
            verified: Some(false),
            message: Some("no locations".into()),
        };
        assert_eq!(breakpoint_extras(&breakpoint), " if i == 2 hit >= 2");
        assert_eq!(breakpoint_status(&breakpoint), " — not bound: no locations");
    }

    /// A real session: a C++ program that walks off the end of its list,
    /// built with clang++ and debugged with lldb-dap (both on `PATH`).
    #[test]
    #[ignore = "needs clang++ and lldb-dap on PATH"]
    fn debugs_a_crashing_program_with_lldb() {
        let h = crate::tools::testing::Harness::new();
        h.write_file(
            "main.cpp",
            "#include <cstdio>\n\
             struct Node { int value; Node* next; };\n\
             int sum(const Node* node) {\n\
             \x20   int total = 0;\n\
             \x20   while (true) {\n\
             \x20       total += node->value;\n\
             \x20       node = node->next;\n\
             \x20       if (node->value == 0) break;\n\
             \x20   }\n\
             \x20   return total;\n\
             }\n\
             int main() {\n\
             \x20   Node c{30, nullptr}, b{20, &c}, a{10, &b};\n\
             \x20   std::printf(\"summing\\n\");\n\
             \x20   std::fflush(stdout);\n\
             \x20   return sum(&a);\n\
             }\n",
        );
        let built = std::process::Command::new("clang++")
            .args(["-g", "-O0", "-o", "crash.exe", "main.cpp"])
            .current_dir(&h.root)
            .status()
            .expect("clang++");
        assert!(built.success());
        let tool = standalone_tool();
        let run = |args: Json| {
            eprintln!("--- {args}");
            let output = tool.run(args, &h.cx());
            let text = h.text(&output);
            eprintln!("{text}");
            assert!(!output.is_error, "{text}");
            text
        };
        let set = run(json!({ "op": "break", "file": "main.cpp", "line": 6, "hit": "2" }));
        assert!(set.contains("main.cpp:6 hit 2"), "{set}");
        let stop = run(json!({ "op": "start", "program": "crash.exe" }));
        assert!(stop.starts_with("Paused: breakpoint"), "{stop}");
        assert!(stop.contains(">#0 sum(") && stop.contains("main.cpp:6"), "{stop}");
        assert!(stop.contains(">6 |") && stop.contains("total += node->value"), "{stop}");
        assert!(stop.contains("total: int = 10"), "the second hit: {stop}");
        assert!(stop.contains("Output:\nsumming\n"), "the program's output, not lldb's banner: {stop}");
        let value = run(json!({ "op": "eval", "expr": "node->value" }));
        assert!(value.starts_with("20"), "{value}");
        let node = run(json!({ "op": "vars", "depth": 2 }));
        assert!(node.contains("value: int = 20"), "node's fields: {node}");
        let stepped = run(json!({ "op": "step_over" }));
        assert!(stepped.starts_with("Paused: step (") && stepped.contains("> 7 |"), "{stepped}");
        run(json!({ "op": "clear" }));
        let crash = run(json!({ "op": "continue" }));
        assert!(crash.starts_with("Paused: exception"), "{crash}");
        assert!(crash.contains("node: const Node * = 0x0000000000000000"), "{crash}");
        let stack = run(json!({ "op": "stack" }));
        assert!(stack.contains("#1 main"), "{stack}");
        let stopped = run(json!({ "op": "stop" }));
        assert!(stopped.starts_with("Stopped debugging"), "{stopped}");
    }
}
