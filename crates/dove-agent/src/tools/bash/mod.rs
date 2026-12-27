//! `bash`: run a shell command and report its output.
//!
//! The command runs in the detected shell ([`shell()`]) with a
//! non-interactive environment, as one process tree that dies on timeout,
//! abort, or (for whatever it left in the background) when the shell exits.
//! In a session, one that waits for someone, stalls or turns out a server
//! runs on as a service instead ([`SessionBash`]). Its output is cleaned up
//! and shortened for the model; the raw stream is kept as an artifact
//! whenever the inline view leaves something out.

mod cd;
mod checks;
pub mod classify;
mod critical;
mod decode;
pub(crate) mod env;
mod mutated;
mod owns;
mod render;
mod run;
mod serving;
mod shell;
mod sink;
mod status;

#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use dove_llm::{Json, ToolSpec};
use dove_os::process::{ProcessTree, Spawned};
use serde_json::json;

pub use checks::CheckRuns;
pub(crate) use checks::outcome as check_outcome;
pub(crate) use critical::{command_start, mutated_paths, shell_script};
pub use env::set_user_env;
pub(crate) use env::{keys_removed, session_command};
pub(crate) use mutated::{MutationKind, mutated_paths as mutated_targets};
pub(crate) use shell::{PreparedCommand, ScriptFile};
pub use shell::{Shell, ShellKind, shell};

pub const NAME: &str = "bash";

use self::{
    render::{FAILED, PASSED, View},
    run::{End, Ran, Watch},
    sink::{Body, Captured, Sink},
};
use super::{
    Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier, numbered,
    read::artifact_path,
    service::{Handover, Services},
    util,
    waiting::{self, Reach, WaitReason},
};

/// Seconds a command may run when the call names no `timeout`. Two minutes
/// covers most builds, test runs and installs, while a command stuck on a
/// network call or a hidden prompt holds the turn up for no longer than that.
const DEFAULT_TIMEOUT: u64 = 120;
/// The largest `timeout` honored, in seconds. Thirty minutes fits a full
/// release build or a slow test suite; anything longer is a process to
/// watch rather than wait for, which is what the `service` tool is for, and
/// the cap bounds how long one stuck call can block the agent.
const MAX_TIMEOUT: u64 = 1800;
/// Commands shorter than this (beyond the shell's own startup) don't report
/// their wall time.
const WALL_TIME_NOTICE: Duration = Duration::from_secs(1);
/// When a command gets the note on per-process cost ([`spawn_notice`]).
#[derive(Clone, Copy, Debug)]
struct SpawnNote {
    /// It started at least this many processes,
    count: u64,
    /// using this much CPU time each or less on average: a shell loop
    /// starting a short program per item (Git Bash starts one in ~20–30 ms
    /// of wall time), not a build whose compilers each work for a while.
    cpu_each: Duration,
}

const SPAWN_NOTE: SpawnNote = SpawnNote { count: 200, cpu_each: Duration::from_millis(50) };

/// How the result of a command handed over as a service, still running,
/// begins ([`compose`]); [`check_outcome`] reads no verdict into it.
const STILL_RUNNING: &str = "[Still running after ";

pub struct BashTool;

impl Tool for BashTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash".into(),
            description: description(shell(), false),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Command line for the shell." },
                    "timeout": {
                        "type": "number",
                        "description": format!("Seconds to wait before killing the command: {DEFAULT_TIMEOUT} by default, {MAX_TIMEOUT} at most.")
                    },
                    "cwd": { "type": "string", "description": "Folder to run in, relative to the session folder (the default)." }
                },
                "required": ["command"]
            }),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        critical_tier(util::str_arg(args, "command").and_then(|command| critical::reason(command, None)))
    }

    /// Also asks before removing the session's folder, the folder the
    /// command runs in (its `cwd` or leading `cd`), or a parent of either,
    /// however it is spelled.
    fn tier_in(&self, args: &Json, cwd: &Path) -> ToolTier {
        let Some(command) = util::str_arg(args, "command") else { return critical_tier(None) };
        let (run, rest) = match util::str_arg(args, "cwd").filter(|dir| !dir.trim().is_empty()) {
            Some(dir) => (util::resolve_path(cwd, dir), command),
            None => match cd::leading_cd(command, shell().kind == ShellKind::Bash) {
                Some((dir, rest)) => (util::resolve_path(cwd, &dir), rest),
                None => (cwd.to_path_buf(), command),
            },
        };
        critical_tier(critical::reason(rest, Some(critical::Dirs { project: cwd, run: &run })))
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        match prepare(&args, cx) {
            Ok(call) => {
                if let Err(message) = owns::check_command(&call.line, &call.dir, cx) {
                    let mut out = util::err(message);
                    out.details.error_kind = Some("ownership");
                    return out;
                }
                call.run(cx, None)
            }
            Err(message) => util::err(message),
        }
    }
}

/// [`BashTool`] for an agent that has the `service` tool. A command that
/// goes silent and idle, on a call that set no timeout, isn't held until
/// the default one kills it, nor is a server that says it is up and then
/// prints nothing, timeout or not: the call ends, saying so, and the
/// command runs on among the session's services, where the agent can wait
/// for it, read it or stop it, until the task's turn ends. A caller
/// without `service` (a flow's Run command node, an agent given `bash`
/// alone) could do none of that, and gets [`BashTool`]: the command runs
/// to its end or its timeout.
pub struct SessionBash {
    services: Arc<Services>,
}

impl SessionBash {
    /// The tool over `services` (the session's, shared by its agents).
    pub fn new(services: Arc<Services>) -> Self {
        Self { services }
    }
}

impl Tool for SessionBash {
    fn spec(&self) -> ToolSpec {
        ToolSpec { description: description(shell(), true), ..BashTool.spec() }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        BashTool.tier(args)
    }

    fn tier_in(&self, args: &Json, cwd: &Path) -> ToolTier {
        BashTool.tier_in(args, cwd)
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        match prepare(&args, cx) {
            Ok(call) => {
                if let Err(message) = owns::check_command(&call.line, &call.dir, cx) {
                    let mut out = util::err(message);
                    out.details.error_kind = Some("ownership");
                    return out;
                }
                call.run(cx, Some(&self.services))
            }
            Err(message) => util::err(message),
        }
    }
}

fn critical_tier(reason: Option<String>) -> ToolTier {
    ToolTier { tier: Tier::Exec, override_reason: reason }
}

/// A validated call.
struct Call {
    line: String,
    dir: PathBuf,
    timeout: Duration,
    /// The call named it (it isn't the default).
    timed: bool,
    /// Set when the requested timeout was changed.
    clamp_notice: Option<String>,
    /// When the result notes the processes it started ([`SPAWN_NOTE`]).
    spawn_note: SpawnNote,
}

fn prepare(args: &Json, cx: &ToolCx) -> Result<Call, String> {
    let command = match args.get("command") {
        Some(Json::String(command)) if !command.trim().is_empty() => command.as_str(),
        Some(Json::String(_)) => return Err("`command` is blank; give the command line to run.".into()),
        _ => return Err("Missing `command`: the command line to run, as a string.".into()),
    };
    let (timeout, clamp_notice) = parse_timeout(args.get("timeout"))?;
    let shell = shell();
    let cwd = match args.get("cwd") {
        None | Some(Json::Null) => None,
        Some(Json::String(raw)) => Some(raw.as_str()).filter(|raw| !raw.trim().is_empty()),
        Some(_) => return Err("`cwd` must be a folder path, as a string.".into()),
    };
    let (dir, line) = match cwd {
        Some(raw) => (directory(cx, raw, "`cwd`")?, command),
        None => match cd::leading_cd(command, shell.kind == ShellKind::Bash) {
            Some((target, rest)) => (directory(cx, &target, "The `cd` target")?, rest),
            None => (cx.cwd.to_path_buf(), command),
        },
    };
    let timed = !matches!(args.get("timeout"), None | Some(Json::Null));
    Ok(Call { line: line.to_owned(), dir, timeout, timed, clamp_notice, spawn_note: SPAWN_NOTE })
}

/// `raw` resolved against the session's directory; it must be a directory.
/// A missing one is answered with the nearest folder that exists and the
/// folders in it, so the next call can name a real one.
fn directory(cx: &ToolCx, raw: &str, what: &str) -> Result<PathBuf, String> {
    let dir = cx.resolve(raw);
    if dir.is_dir() {
        return Ok(dir);
    }
    if dir.exists() {
        return Err(format!("{what} {} is a file, not a folder.", util::slash(&dir)));
    }
    let mut message = format!("{what} {} does not exist", util::slash(&dir));
    if let Some(near) = dir.ancestors().skip(1).find(|dir| dir.is_dir()) {
        let mut folders: Vec<String> = std::fs::read_dir(near)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        folders.sort();
        let shown = if folders.is_empty() {
            "no folders".to_owned()
        } else if folders.len() > 12 {
            format!("{}, … ({} folders)", folders[..12].join(", "), folders.len())
        } else {
            folders.join(", ")
        };
        let near = match util::display_path(cx.cwd, near) {
            dot if dot == "." => "the session folder".to_owned(),
            other => other,
        };
        message.push_str(&format!("; the nearest folder that does is {near}, holding {shown}"));
    }
    message.push_str(&format!(
        ". Paths are relative to the session folder, {}; leave `cwd` out to run there, or create the folder in the command (`mkdir -p dir && cd dir && …`).",
        util::slash(cx.cwd)
    ));
    Err(message)
}

/// The deadline, and a note when the request was changed. Absent: the
/// default; above the maximum, or zero/negative (read as "no limit", which
/// is not offered): the maximum; fractions round up.
fn parse_timeout(raw: Option<&Json>) -> Result<(Duration, Option<String>), String> {
    let seconds = match raw {
        None | Some(Json::Null) => return Ok((Duration::from_secs(DEFAULT_TIMEOUT), None)),
        Some(Json::Number(number)) => number.as_f64(),
        Some(Json::String(text)) => text.trim().parse::<f64>().ok(),
        Some(_) => None,
    };
    let Some(seconds) = seconds.filter(|seconds| !seconds.is_nan()) else {
        return Err("`timeout` takes a number of seconds, such as 300.".into());
    };
    let max = Duration::from_secs(MAX_TIMEOUT);
    if seconds <= 0.0 {
        let note = format!("There is no unlimited `timeout`; used the maximum, {MAX_TIMEOUT} s ({} min).", MAX_TIMEOUT / 60);
        return Ok((max, Some(note)));
    }
    let rounded = seconds.ceil();
    if rounded > MAX_TIMEOUT as f64 {
        let note = format!(
            "`timeout` {} s is above the {MAX_TIMEOUT} s ({} min) maximum; used {MAX_TIMEOUT} s.",
            trim_number(seconds),
            MAX_TIMEOUT / 60
        );
        return Ok((max, Some(note)));
    }
    Ok((Duration::from_secs(rounded as u64), None))
}

fn trim_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 { format!("{}", value as i64) } else { format!("{value}") }
}

impl Call {
    /// Runs the command. With the session's `services`, it is watched for
    /// a stop for a person, and one that stops on nothing anyone can see
    /// is kept running as one of them ([`SessionBash`]).
    fn run(self, cx: &ToolCx, services: Option<&Services>) -> ToolOutput {
        let shell = shell();
        if shell.is_git_bash() {
            shell::begin_measuring_startup();
        }
        let id = artifact_id(cx.call_id);
        // A check run again: was the tree left as its last run left it?
        let rerun = checks::is_check(&self.line).then(|| cx.checks.before(&self.dir, &self.line));
        // A check inside a longer line records its own exit status.
        let instrumented = (shell.kind == ShellKind::Bash).then(|| checks::instrument(&self.line)).flatten();
        let status_file = instrumented.as_ref().map(|_| artifact_path(cx.artifacts_dir, &format!("{id}-checks")));
        let line = instrumented.as_ref().map_or(self.line.as_str(), |(line, _)| line.as_str());
        let PreparedCommand { command: mut process, mut script } =
            session_command(shell, line, cx.scratch.map(|scratch| &**scratch), Some(cx.artifacts_dir));
        process.current_dir(&self.dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (key, value) in cx.env {
            process.env(key, value);
        }
        if let Some(file) = &status_file {
            let _ = std::fs::create_dir_all(cx.artifacts_dir);
            let _ = std::fs::remove_file(file);
            process.env(checks::STATUS_ENV, file.to_string_lossy().replace('\\', "/"));
        }
        ProcessTree::prepare(&mut process);

        let mut sink = Sink::new(artifact_path(cx.artifacts_dir, &id));
        let program = shell.program.display().to_string();
        // Files the command makes or changes are this agent's own (`write`).
        let running = cx.snapshots.command_started_for(cx.agent);
        let watch = services.map(|services| Watch { limits: services.limits(), stall: !self.timed });
        let ran = run::execute(process, Some(self.timeout), cx, &mut sink, &program, watch);
        drop(running);
        let mut ran = match ran {
            Ok(ran) => ran,
            Err(message) => return util::err(message),
        };
        let mut captured = sink.finish();
        // Left running: it goes on as a service. (Should that fail, letting
        // go of it here stops it.)
        let why = match &ran.end {
            End::Waiting(reason) => Some(Handover::Waiting(reason.clone())),
            End::Serving { port, .. } => Some(Handover::Serving { port: *port }),
            _ => None,
        };
        let kept = match (ran.live.take(), services, why) {
            (Some(mut running), Some(services), Some(why)) => {
                running.script = script.take();
                services.adopt(&self.line, &self.dir, running, why, printed(&captured), cx).ok()
            }
            _ => None,
        };
        drop(script);
        // A silence, or a server up, is news about a command that runs on,
        // not its failure.
        let runs_on = kept.is_some() && matches!(&ran.end, End::Waiting(WaitReason::Stalled { .. }) | End::Serving { .. });
        let failed = !runs_on && !matches!(&ran.end, End::Exited(status) if status.success());
        let check_footers = match (&instrumented, &status_file) {
            (Some((_, names)), Some(file)) => {
                let status = std::fs::read_to_string(file).unwrap_or_default();
                let _ = std::fs::remove_file(file);
                checks::footers(names, &status, &captured)
            }
            _ => Vec::new(),
        };
        // A test or build run that exited passing, as the whole command,
        // with no failure in its output: its summary lines; the log is
        // saved. One still running (handed over) has passed nothing yet.
        let exited = matches!(&ran.end, End::Exited(_));
        let summary = (exited && !failed && captured.lines >= checks::MIN_LINES && checks::is_whole_check(&self.line))
            .then(|| checks::summary(&captured))
            .flatten();
        let summarized = summary.is_some();
        let mut view = match summary {
            Some(summary) => {
                View { body: format!("Passed. Its summary lines, of {} lines of output:\n{summary}", captured.lines), ..View::default() }
            }
            None => {
                let kind = classify::classify_kind(&self.line);
                render::view_classified(&captured, if failed { FAILED } else { PASSED }, &kind)
            }
        };
        if summarized || view.needs_artifact() {
            captured.save();
        }
        let mut unchanged_check = false;
        if let (Some(rerun), End::Exited(_)) = (&rerun, &ran.end) {
            let same = cx.checks.after(rerun, &view.body);
            if let Some(step) = rerun.unchanged_since {
                unchanged_check = same;
                let note = format!("Unchanged since the run at step {step}: same files, same result expected.");
                view = if same {
                    View { body: format!("{note} Same output as then."), ..View::default() }
                } else {
                    View { body: format!("{note}\n{}", view.body), ..view }
                };
            }
        }

        let mut notices = Vec::new();
        if let End::Exited(_) = ran.end {
            let startup = if shell.is_git_bash() { shell::startup_cost() } else { Duration::ZERO };
            if ran.elapsed.saturating_sub(startup) >= WALL_TIME_NOTICE {
                notices.push(format!("Ran for {}.", format_duration(ran.elapsed)));
            }
        }
        notices.extend(self.clamp_notice.clone());
        if let Some(count) = ran.stopped {
            notices.push(leftovers_notice(count));
        }
        match &ran.end {
            End::TimedOut { flowing, quiet, any_output } => {
                notices.push(timeout_notice(*flowing, *quiet, *any_output));
                if !flowing && let Some(question) = asked(&captured) {
                    notices.push(waiting::unanswered_note(&question, false));
                }
            }
            End::Waiting(reason) => {
                let reach = kept.as_deref().map_or(Reach::Stopped, Reach::Kept);
                notices.push(format!("{}\n{}", reason.says("It"), reason.next(reach)));
            }
            End::Serving { said, port } => {
                let quiet = services.map_or_else(|| waiting::Limits::default().served, |services| services.limits().served);
                notices.push(serving_notice(said.as_deref(), *port, quiet, kept.as_deref()));
            }
            // A command that succeeded got whatever answer it needed.
            End::Exited(status) => {
                if !status.success()
                    && let Some(question) = asked(&captured)
                {
                    notices.push(waiting::unanswered_note(&question, true));
                }
            }
            End::Aborted => {}
        }
        if !matches!(ran.end, End::Aborted)
            && let Some(note) = ran.spawned.and_then(|spawned| spawn_notice(spawned, ran.elapsed, self.spawn_note))
        {
            notices.push(note);
        }
        if shell.is_git_bash()
            && let Some(hint) = path_conversion_hint(&self.line, &view.body)
        {
            notices.push(hint);
        }
        if failed && let Some(hint) = module_hint(&self.line, &self.dir, cx.cwd, &view.body) {
            notices.push(hint);
        }
        if let Some(error) = &captured.error {
            notices.push(format!("Could not save the full output: {error}."));
        }

        let mut footers = footers(&view, &id, captured.artifact.is_some());
        let check_failed = failed || check_footers.iter().any(|footer| checks::footer_failed(footer));
        if exited && let Some(delta) = checks::causal_delta(&self.line, printed(&captured), check_failed, unchanged_check) {
            footers.insert(0, delta);
        }
        footers.splice(0..0, check_footers);
        let text = compose(&ran, kept.as_deref(), self.timeout, &view.body, &notices, &footers);
        let mut output = ToolOutput {
            content: vec![util::text(text)],
            is_error: failed,
            details: ToolDetails { artifact: captured.artifact.clone(), exit: exit_of(&ran.end, kept.is_some()), ..ToolDetails::default() },
        };
        if let End::Waiting(reason) = &ran.end {
            reason.show(cx, &mut output);
        }
        output
    }
}

/// `bash-<call id>`, with anything but ASCII letters, digits, `-` and `_`
/// replaced, so it is a valid `artifact://` id.
fn artifact_id(call_id: &str) -> String {
    let clean: String = call_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("bash-{}", if clean.is_empty() { "call" } else { &clean })
}

/// How a run ended, for the chat; `None` while it runs on as a service
/// (`kept`).
fn exit_of(end: &End, kept: bool) -> Option<dove_agent_model::Exit> {
    use dove_agent_model::Exit;
    match end {
        End::Exited(status) => status::exit(*status),
        End::TimedOut { .. } => Some(Exit::Timeout),
        End::Aborted => Some(Exit::Aborted),
        End::Waiting(_) | End::Serving { .. } if kept => None,
        End::Waiting(_) | End::Serving { .. } => Some(Exit::Stopped),
    }
}

/// What the command printed, as far as it is kept in memory: all of it,
/// or its end.
fn printed(captured: &Captured) -> &str {
    match &captured.body {
        Body::Whole(text) | Body::Split { tail: text, .. } => text,
    }
}

/// The question the command asked and got no answer to, read off the end
/// of what it printed.
fn asked(captured: &Captured) -> Option<String> {
    /// As much of the end as a question and what followed it take.
    const END: usize = 2048;
    let printed = printed(captured);
    let mut from = printed.len().saturating_sub(END);
    while !printed.is_char_boundary(from) {
        from += 1;
    }
    waiting::unanswered(&dove_build::ansi::strip(&printed[from..])).map(str::to_owned)
}

/// The result text: what happened first when the command didn't end by
/// itself (a timeout, a stop for a person, a server up: `kept` names the
/// service it then runs on as), then the output, notices and exit status,
/// then footers.
fn compose(ran: &Ran, kept: Option<&str>, timeout: Duration, body: &str, notices: &[String], footers: &[String]) -> String {
    let mut sections: Vec<String> = Vec::new();
    match &ran.end {
        End::Aborted => {
            if !body.is_empty() {
                sections.push(body.to_owned());
            }
            sections.extend(footers.iter().cloned().reduce(|a, b| format!("{a}\n{b}")));
            sections.push("[Cancelled]".to_owned());
            return sections.join("\n\n");
        }
        End::TimedOut { .. } => {
            let head = format!("[Stopped at the {} s timeout]", timeout.as_secs());
            sections.push(if body.is_empty() { format!("{head}\n(no output)") } else { format!("{head}\n{body}") });
        }
        End::Waiting(reason) => {
            let (after, why) = (format_duration(ran.elapsed), reason.brief());
            let head = match kept {
                Some(name) => format!("{STILL_RUNNING}{after}, as service `{name}`: {why}]"),
                None => format!("[Stopped after {after}: {why}]"),
            };
            sections.push(if body.is_empty() { format!("{head}\n(no output)") } else { format!("{head}\n{body}") });
        }
        End::Serving { .. } => {
            let after = format_duration(ran.elapsed);
            let head = match kept {
                Some(name) => format!("{STILL_RUNNING}{after}, as service `{name}`: it is a server, up]"),
                None => format!("[Stopped after {after}: it is a server, and could not be kept running]"),
            };
            sections.push(if body.is_empty() { format!("{head}\n(no output)") } else { format!("{head}\n{body}") });
        }
        End::Exited(status) => sections.push(if !body.is_empty() {
            body.to_owned()
        } else if status.success() {
            "(finished, no output)".to_owned()
        } else {
            "(no output)".to_owned()
        }),
    }
    let mut tail: Vec<String> = notices.to_vec();
    if let End::Exited(status) = &ran.end {
        tail.extend(status::describe(*status));
    }
    if !tail.is_empty() {
        sections.push(tail.join("\n"));
    }
    if !footers.is_empty() {
        sections.push(footers.join("\n"));
    }
    sections.join("\n\n")
}

/// What the inline view left out, and how `read` gets it back (`saved`:
/// the full output is in the artifact `id`). Line numbers are the
/// artifact's.
fn footers(view: &View, id: &str, saved: bool) -> Vec<String> {
    let link = format!("artifact://{id}");
    let mut footers = Vec::new();
    if let Some(elided) = view.elided {
        let (first, last) = (elided.head_end + 1, elided.tail_start - 1);
        let bytes = util::format_bytes(elided.bytes);
        let (what, size, verb, them) = if elided.lines == 1 {
            (format!("Line {first}"), bytes, "is", "it")
        } else {
            (format!("Lines {first}-{last}"), format!("{} lines, {bytes}", elided.lines), "are", "them")
        };
        let total = elided.total;
        footers.push(if saved {
            format!(
                "[{what} of {total} ({size}) {verb} not shown. Full output: {link}; read it with \"offset\": {first}, \"limit\": {} to see {them}.]",
                elided.lines
            )
        } else {
            format!("[{what} of {total} ({size}) {verb} not shown.]")
        });
    }
    let max = render::MAX_LINE_BYTES;
    if saved && let (Some(&first), Some(&last)) = (view.cut.first(), view.cut.last()) {
        footers.push(if first == last {
            format!(
                "[Line {first} is longer than {max} bytes and was shortened; read {link} with \"offset\": {first}, \"limit\": 1, \"raw\": true for all of it.]"
            )
        } else {
            format!(
                "[{} lines between {first} and {last} are longer than {max} bytes and were shortened; read {link} with \"raw\": true for them uncut.]",
                view.cut.len()
            )
        });
    } else if !saved && !view.cut.is_empty() {
        footers.push(format!("[{} lines longer than {max} bytes were shortened.]", view.cut.len()));
    }
    if saved && footers.is_empty() {
        footers.push(format!("[Full output: {link}]"));
    }
    footers
}

fn leftovers_notice(count: Option<usize>) -> String {
    let what = match count {
        Some(1) => "Stopped 1 background process that was still running when the command finished.".to_owned(),
        Some(count) => format!("Stopped {count} background processes that were still running when the command finished."),
        None => "Stopped background processes that were still running when the command finished.".to_owned(),
    };
    format!("{what} Start servers, watchers and other lasting processes with the `service` tool.")
}

/// What the agent is told of a server `bash` stopped waiting for: what
/// gave it away (its ready line `said`, else a listener on `port`), after
/// `quiet` of silence, and the service `kept` it runs on as.
fn serving_notice(said: Option<&str>, port: Option<u16>, quiet: Duration, kept: Option<&str>) -> String {
    let sign = match (said, port) {
        (Some(said), _) => format!("it printed `{}`", util::truncate_chars(said, 160).0),
        (None, Some(port)) => format!("it listens on port {port}"),
        (None, None) => "it looks like one".to_owned(),
    };
    let quiet = format_duration(quiet);
    match kept {
        Some(name) => format!(
            "It is a server, up and waiting for requests: {sign}, then nothing for {quiet}. A server never ends by itself, so \
             this call doesn't wait for it: it keeps running in the background as service `{name}`. `service logs` reads it, \
             `service stop` ends it, and it is stopped when this task's turn ends. Start the next server with the `service` \
             tool (`ready_port` or `ready_log`): it is then ready as soon as it is up."
        ),
        None => format!(
            "It is a server, up and waiting for requests: {sign}, then nothing for {quiet}. It could not be kept running, so \
             it was stopped: start servers with the `service` tool."
        ),
    }
}

fn timeout_notice(flowing: bool, quiet: Duration, any_output: bool) -> String {
    let state = if flowing {
        "It was still printing when time ran out, so it was likely making progress.".to_owned()
    } else if any_output {
        format!("It had printed nothing for {}; it may be hung or waiting for input.", format_duration(quiet))
    } else {
        "It never printed anything; it may be hung or waiting for input.".to_owned()
    };
    format!("{state} Give it a larger `timeout`, or use the `service` tool for something that keeps running.")
}

/// The per-process cost note, when what a command started in `elapsed`
/// looks like a program started per item (`note`).
fn spawn_notice(spawned: Spawned, elapsed: Duration, note: SpawnNote) -> Option<String> {
    let Spawned { count, cpu } = spawned;
    if count < note.count || cpu > note.cpu_each * u32::try_from(count).unwrap_or(u32::MAX) {
        return None;
    }
    let seconds = elapsed.as_secs_f64();
    let took = if seconds < 10.0 { format!("{seconds:.1} s") } else { format!("{seconds:.0} s") };
    let each = elapsed.as_millis() / u128::from(count);
    Some(format!(
        "Spawned {} processes in {took} (~{each} ms each on Windows): do per-item work inside one program (python, node, awk, \
         a single date call with a format loop) instead of starting a program per item.",
        numbered::thousands(usize::try_from(count).unwrap_or(usize::MAX))
    ))
}

/// Git Bash rewrote a `/x` argument into a Windows path: its install
/// directory shows up in the output although the command never named it.
fn path_conversion_hint(command: &str, output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    let symptom = ["c:/program files/git/", "c:\\program files\\git\\"].iter().any(|marker| lower.contains(marker));
    let named = command.to_ascii_lowercase().contains("program files");
    (symptom && !named).then(|| {
        "Git Bash rewrote an argument starting with `/` into a path under `C:/Program Files/Git/`. \
         Put `MSYS_NO_PATHCONV=1` before the command (or double the slash, `//x`) to keep it as written."
            .to_owned()
    })
}

/// Python couldn't import a package of the project because the command
/// ran outside it (from the scratch folder, say): `<project>/<x>` (or
/// `src/<x>`) is there, the run folder isn't the project, or the line
/// changed folder itself.
fn module_hint(command: &str, dir: &Path, project: &Path, output: &str) -> Option<String> {
    let at = output.find("No module named ")? + "No module named ".len();
    let name: String =
        output[at..].trim_start_matches(['\'', '"']).chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    if name.is_empty() {
        return None;
    }
    let outside = !dir.starts_with(project)
        || command.split([';', '&', '|', '(']).any(|part| {
            let part = part.trim_start();
            part.starts_with("cd ") || part.starts_with("pushd ")
        });
    if !outside {
        return None;
    }
    let package = |root: &Path| root.join(&name).join("__init__.py").is_file() || root.join(format!("{name}.py")).is_file();
    let shown = project.display().to_string().replace('\\', "/");
    if package(project) {
        Some(format!(
            "`{name}` is this project's package, and the command ran outside the project, where Python can't import it: \
             run it from the project (`cd {shown} && …`, with any scratch data in $TMPDIR) or install the project (`pip install -e .`)."
        ))
    } else if package(&project.join("src")) {
        Some(format!(
            "`{name}` is this project's package (under `src/`), and Python can't import it from where the command ran: \
             install the project (`pip install -e .`) or set `PYTHONPATH={shown}/src`."
        ))
    } else {
        None
    }
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    if seconds < 60.0 {
        format!("{seconds:.1} s")
    } else {
        let whole = duration.as_secs();
        format!("{} min {} s", whole / 60, whole % 60)
    }
}

/// What [`SessionBash`] adds to the description: a command gone silent on
/// a call that set no timeout, or a server up, is kept, not killed, until
/// the task's turn ends. The times are [`waiting::Limits`]' defaults.
const KEPT: &str = " A command that prints nothing and does no work for a minute, on a call that set no `timeout`, isn't \
                    held to the default one: the call ends saying so, and the command keeps running as a service to \
                    `wait` for, read or `stop`. Give a command that is meant to sit silent (a `sleep`, a wait on \
                    another machine) a `timeout`: it is then waited for that long, or until it has sat silent and idle \
                    for 10 minutes. A server that says it is up (`Local: http://localhost:5173/`, `Listening on port \
                    3000`) and then prints nothing for 20 seconds is kept the same way, `timeout` or not. A command kept \
                    running is stopped when the task's turn ends; start a server that should outlive it with the \
                    `service` tool.";
/// And where a process can be seen stopped for the terminal (Unix).
const STOPPED: &str = "; one found waiting on the terminal is stopped, its question quoted";

/// What `bash` does about a command that puts up a dialog (where dialogs
/// are watched: [`waiting::watches_windows`]): in a
/// session it is kept like a silent one, `timeout` or not (nobody can
/// press the button once the call is over), outside one it is stopped,
/// once the dialog has stood over an idle program for ten seconds.
const DIALOG_KEPT: &str = " A command that puts up a dialog (a message box, an assertion) is kept the same way, \
                           `timeout` or not: the call ends with the dialog's title, text and buttons and a picture of it, \
                           and the command keeps running as a service whose dialog the `computer` tool can answer.";
const DIALOG_STOPPED: &str = " A command that puts up a dialog (a message box, an assertion) and leaves it up for \
                              ten seconds, doing nothing else, is stopped, and the result has the dialog's title, text and \
                              buttons and a picture of it.";

/// The tool description, for the shell commands will run in; `in_session`
/// for [`SessionBash`].
fn description(shell: &Shell, in_session: bool) -> String {
    let kept = if in_session { KEPT } else { "" };
    let stopped = if in_session && cfg!(unix) { STOPPED } else { "" };
    let dialog = if !waiting::watches_windows() {
        ""
    } else if in_session {
        DIALOG_KEPT
    } else {
        DIALOG_STOPPED
    };
    let mut text = format!(
        "Run a command line in a shell and get back what it printed (stdout and stderr together, in order) and how it exited.\n\
         \n\
         Parameters:\n\
         - `command`: the command line. Chain steps that depend on each other with `&&`; commands that don't go in separate `bash` calls of the same step, which run at the same time.\n\
         - `cwd`: folder to run in, relative to the session folder (the default). A command that starts with `cd <dir> &&` runs the rest in that folder the same way.\n\
         - `timeout`: seconds until the command and everything it started are killed; default {DEFAULT_TIMEOUT} ({} min), at most {MAX_TIMEOUT} ({} min). Larger values are lowered to the maximum.\n\
         \n\
         Nothing is interactive: stdin is closed, pagers print straight through, editors exit at once, and git, package managers and cloud CLIs are told not to prompt (`CI=true`, `GIT_TERMINAL_PROMPT=0`, `TERM=dumb`, `NO_COLOR=1`). A program that asks anyway reads the end of its input instead of an answer; when it fails for that, the result names the question{stopped}. Then run it again so that it doesn't ask, or start it with the `service` tool and answer with `send`.{kept}{dialog}\n\
         Processes left in the background (`&`, `nohup`) are stopped when the command finishes; start servers and watchers with the `service` tool.\n\
         Put scratch files in `$TMPDIR` (also `TMP` and `TEMP`): a folder of this session's own, deleted when it ends.\n\
         {keys}\n\
         Long output is cut down to its start and end (mostly the end when the command fails), with colors and progress redraws removed and repeated lines merged; a test or build command that is the whole command line and passes comes back as its summary lines (counts, timing). The full output is then saved as `artifact://<id>`; open it with `read`. A test or build inside a longer line (a pipe, `&&`, `;`) gets a `[check: …]` line with its own exit status, and one run again on files unchanged since its last run says so.\n\
         \n\
         Example: {{\"command\": \"cargo test -p parser\", \"cwd\": \"crates\", \"timeout\": 600}}\n\
         \n\
         Avoid trimming output yourself with `| head` or `| tail`: it hides the errors you need, and the tool already shortens output while keeping all of it.\n",
        DEFAULT_TIMEOUT / 60,
        MAX_TIMEOUT / 60,
        keys = env::keys_removed(),
    );
    text.push('\n');
    text.push_str(&match shell.kind {
        ShellKind::Bash if dove_os::shells::MSYS => "Shell: Git Bash on Windows, so use bash syntax throughout: environment variables are `$TEMP`, not `%TEMP%`; set one with `export X=1`; list and copy with `ls` and `cp`. A lone `&` backgrounds the command to its left instead of chaining. Both `C:/dir` and `/c/dir` work as paths, and `/tmp` is `$TMPDIR`. PowerShell runs only when called: `powershell -NoProfile -Command '...'`.\n\
             Starting a program costs ~20–30 ms here: do per-item work inside one program (python, awk), not in a loop that starts one per item.\n\
             Before starting a Windows program, Git Bash rewrites any argument that looks like a Unix path (`/x`), so `cmd /c`, `findstr /i` or `git log --format=/...` get garbled arguments; prefix such commands with `MSYS_NO_PATHCONV=1`.\n\
             Native programs (Python, node) can't open the shell's own path names: `/tmp/...` written in a script file, `/c/...`, or what `pwd` prints. Give them Windows paths: `$TMPDIR` is one, and `$(cygpath -w \"$PWD\")` converts the rest.\n\
             `sed -i` here rewrites CRLF line endings to LF; change CRLF files with `edit`."
            .to_owned(),
        ShellKind::Bash if shell.program.ends_with("sh") && !shell.program.ends_with("bash") => {
            format!("Shell: {}, a POSIX sh: no bash-only syntax such as `[[ ]]` or arrays.", shell.program.display())
        }
        ShellKind::Bash => "Shell: bash.".to_owned(),
        ShellKind::PowerShell => {
            let mut text = String::from(
                "Shell: PowerShell, no profile loaded. Use its syntax: `$env:NAME` reads an environment variable, `;` separates commands, and cmdlets such as Get-ChildItem or Select-String do the work.",
            );
            if shell.is_windows_powershell() {
                text.push_str(" It is Windows PowerShell 5, where `&&` and `||` do not exist; write `a; if ($?) { b }`.");
            }
            text
        }
    });
    text
}
