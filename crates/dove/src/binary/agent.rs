//! The lead agent's `binary_show` tool: open a place in a binary in the
//! Binary view of the agent's project, opening the binary there first.
//! It never moves the user's view (state 21): the place waits in the
//! Binary view, and the step's card in the chat links to it. Zword's own
//! tools (through the MCP hub) do the analysis.
//!
//! The tool runs on a tool thread; the showing is a job for the UI thread,
//! answered over a channel once the place is shown (or can't be).

use std::{
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use dove_agent::tools::{HostTool, ToolCx, ToolOutput};
use dove_binary::wire;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{
    ShowInBinary,
    session::{BinarySession, ImportFacts, Place, registry},
};
use crate::{project::NoticeLevel, workspace::notify};

type Job = Box<dyn FnOnce(&mut App) + Send>;

/// How long the tool waits for a binary to open and the place to resolve.
const WAIT: Duration = Duration::from_secs(120);

const DESCRIPTION: &str = "Opens a place in a binary (a program, library or package) in dove's Binary \
view of this project without moving the user's view (your step in the chat links to it): the binary opens there if it isn't open, at `function` (a name) or `address` (hex, anywhere \
inside a function), or at its entry. `binary`: a path (relative to your working folder, or absolute) or the binary_id of an \
open binary. `note`: one line shown to the user with it. Use it to point the user at what you are explaining; use \
the binary analysis tools to read the code.";

/// The `binary_show` tool (one per session; every call reaches the
/// Binary view of the window showing the agent's project).
pub fn agent_tool(cx: &mut App) -> Arc<dyn HostTool> {
    let jobs = match cx.try_global::<JobsGlobal>() {
        Some(global) => global.0.clone(),
        None => {
            let (jobs, queue) = smol::channel::unbounded::<Job>();
            cx.spawn(async move |cx| {
                while let Ok(job) = queue.recv().await {
                    cx.update(|cx| job(cx));
                }
            })
            .detach();
            cx.set_global(JobsGlobal(jobs.clone()));
            jobs
        }
    };
    Arc::new(ShowTool { jobs })
}

struct JobsGlobal(smol::channel::Sender<Job>);

impl Global for JobsGlobal {}

struct ShowTool {
    jobs: smol::channel::Sender<Job>,
}

/// A call's arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    binary: String,
    function: Option<String>,
    address: Option<u64>,
    note: Option<String>,
}

/// Read a call's arguments.
fn parse(args: &Value) -> Result<Request, String> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let binary = text("binary").ok_or("`binary` is required: a path or the binary_id of an open binary")?;
    let address = match args.get("address") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(value) => Some(parse_address(value).ok_or_else(|| format!("`address` must be hexadecimal like 0x401000, not {value}"))?),
    };
    Ok(Request { binary, function: text("function"), address, note: text("note") })
}

/// `0x401000`, `401000h`, `401000`, or a number.
fn parse_address(value: &Value) -> Option<u64> {
    if let Some(address) = wire::parse_address(value) {
        return Some(address);
    }
    let text = value.as_str()?.trim();
    let digits = text.strip_suffix(['h', 'H']).unwrap_or(text);
    u64::from_str_radix(digits, 16).ok()
}

/// What the tool tells the agent it showed.
fn shown_text(name: &str, binary_id: Option<&str>, facts: Option<&ImportFacts>, place: &Place) -> String {
    let function = match (&place.name, place.function) {
        (Some(function), Some(start)) => Some(format!("{function} ({})", wire::hex(start))),
        (None, Some(start)) => Some(format!("the function at {}", wire::hex(start))),
        (_, None) => None,
    };
    let binary = match facts {
        Some(facts) if facts.architecture.is_empty() => format!("{name} ({})", facts.format),
        Some(facts) => format!("{name} ({} {})", facts.format, facts.architecture),
        None => name.to_owned(),
    };
    let mut text = match (function, place.address) {
        (Some(function), Some(address)) if Some(address) != place.function => {
            format!("The user's Binary view shows {} in {function} of {binary}.", wire::hex(address))
        }
        (Some(function), _) => format!("The user's Binary view shows {function} of {binary}."),
        (None, Some(address)) => format!("The user's Binary view shows {} of {binary}, outside any function found.", wire::hex(address)),
        (None, None) => format!("The user's Binary view shows {binary}."),
    };
    if let Some(id) = binary_id {
        text.push_str(&format!(" binary_id: {id}"));
    }
    text
}

fn text_output(text: String, is_error: bool) -> ToolOutput {
    ToolOutput { content: vec![dove_llm::Content::Text { text, text_signature: None }], is_error, details: Default::default() }
}

/// `binary` as the Binary view takes it: an ID as it is, a path relative
/// to the agent's folder `cwd` (its task's worktree, where its own tools
/// read files) made absolute.
fn in_cwd(binary: &str, cwd: &Path) -> String {
    if wire::common::valid_binary_id(&binary.to_ascii_lowercase()) || Path::new(binary).is_absolute() {
        return binary.to_owned();
    }
    cwd.join(binary).to_string_lossy().into_owned()
}

/// The session of the project `cwd` is in.
fn session_for(cwd: &Path, cx: &App) -> Option<Entity<BinarySession>> {
    registry::sessions(cx).into_iter().find(|session| crate::tasks::in_project(&session.read(cx).root(cx))(cwd))
}

/// On the UI thread: open and show `request` in the Binary view of the
/// project `cwd` is in; `answer` gets what was shown.
fn show(request: Request, cwd: &Path, answer: mpsc::Sender<Result<String, String>>, cx: &mut App) {
    let fail = |message: String| {
        let _ = answer.send(Err(message));
    };
    let Some(session) = session_for(cwd, cx) else {
        return fail("No dove window has this project open, so there is no Binary view to show it in.".to_owned());
    };
    let Some(workspace) = session.read(cx).workspace().upgrade() else {
        return fail("The project's window closed.".to_owned());
    };
    let Some(window) = crate::projects::window_of(workspace.entity_id(), cx) else {
        return fail("No dove window has this project open, so there is no Binary view to show it in.".to_owned());
    };
    let resolved = in_cwd(&request.binary, cwd);
    let already_open = {
        let session = session.read(cx);
        if wire::common::valid_binary_id(&resolved.to_ascii_lowercase()) {
            session.binaries().iter().any(|b| b.binary_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&resolved)))
        } else if let Ok(canonical) = std::fs::canonicalize(&resolved) {
            session.binaries().iter().any(|b| b.path == canonical)
        } else {
            false
        }
    };
    if !already_open {
        if wire::common::valid_binary_id(&resolved.to_ascii_lowercase()) {
            return fail("That binary ID is not open in this window's Binary view.".to_owned());
        }
        let Ok(canonical) = std::fs::canonicalize(&resolved) else {
            return fail(format!("The binary path {} does not exist.", request.binary));
        };
        let root = session.read(cx).root(cx);
        let canon_root = std::fs::canonicalize(&root).unwrap_or(root);
        let canon_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        if !canonical.starts_with(&canon_root) && !canonical.starts_with(&canon_cwd) {
            return fail(
                "Only binaries inside this project (or already open in Binary view) can be shown. Ask the user to open external files with Open in Binary."
                    .to_owned(),
            );
        }
    }
    let action = ShowInBinary { binary: resolved, function: request.function, address: request.address };
    let note = request.note;
    let shown = window.update(cx, |_, window, cx| {
        let shown = workspace.update(cx, |workspace, cx| workspace.show_in_binary(&action, false, window, cx));
        if shown.is_ok()
            && let Some(note) = note
        {
            notify(window, cx, NoticeLevel::Info, wire::text::label(&note));
        }
        shown
    });
    let (key, shown) = match shown {
        Ok(Ok(shown)) => shown,
        Ok(Err(message)) => return fail(message),
        Err(_) => return fail("The project's window closed.".to_owned()),
    };
    cx.spawn(async move |cx| {
        let place = shown.await;
        let text = cx.update(|cx| {
            let place = place.map_err(|message| message.to_string())?;
            let session = session.read(cx);
            // The binary shown, whichever is in front now.
            let binary = session.get(key).ok_or("the binary was closed")?;
            Ok(shown_text(&binary.name, binary.binary_id.as_deref(), binary.facts.as_ref(), &place))
        });
        let _ = answer.send(text);
    })
    .detach();
}

impl HostTool for ShowTool {
    fn name(&self) -> &str {
        "binary_show"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "binary": { "type": "string", "description": "A path (relative to your working folder, or absolute), or the binary_id of an open binary" },
                "function": { "type": "string", "description": "A function's name" },
                "address": { "type": "string", "description": "A hexadecimal address, like 0x140001300" },
                "note": { "type": "string", "description": "One line shown to the user with it" }
            },
            "required": ["binary"],
            "additionalProperties": false
        })
    }

    fn run(&self, args: Value, cx: &ToolCx) -> ToolOutput {
        let request = match parse(&args) {
            Ok(request) => request,
            Err(message) => return text_output(message, true),
        };
        let (answer, answered) = mpsc::channel();
        let cwd = cx.cwd.to_path_buf();
        let job: Job = Box::new(move |cx: &mut App| show(request, &cwd, answer, cx));
        if self.jobs.try_send(job).is_err() {
            return text_output("dove is shutting down".to_owned(), true);
        }
        let started = Instant::now();
        loop {
            match answered.recv_timeout(Duration::from_millis(200)) {
                Ok(Ok(text)) => return text_output(text, false),
                Ok(Err(message)) => return text_output(message, true),
                Err(mpsc::RecvTimeoutError::Disconnected) => return text_output("dove is shutting down".to_owned(), true),
                Err(mpsc::RecvTimeoutError::Timeout) if cx.abort.is_aborted() => return text_output("Stopped.".to_owned(), true),
                Err(mpsc::RecvTimeoutError::Timeout) if started.elapsed() >= WAIT => {
                    return text_output("The binary is still opening; the Binary view shows the place once it is ready.".to_owned(), false);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn arguments_name_a_binary_and_maybe_a_place() {
        let request = parse(&json!({"binary": " bin/app.exe ", "function": "main", "address": "0x401010", "note": "the check"})).unwrap();
        assert_eq!(
            request,
            Request {
                binary: "bin/app.exe".into(),
                function: Some("main".into()),
                address: Some(0x401010),
                note: Some("the check".into())
            }
        );
        assert_eq!(parse(&json!({"binary": "a.dll", "address": "10001300h"})).unwrap().address, Some(0x1000_1300));
        assert_eq!(parse(&json!({"binary": "a.dll", "address": 4096})).unwrap().address, Some(4096));
        assert_eq!(
            parse(&json!({"binary": "a.dll", "function": "  ", "address": ""})).unwrap(),
            Request { binary: "a.dll".into(), function: None, address: None, note: None }
        );
        assert!(parse(&json!({"function": "main"})).unwrap_err().contains("`binary` is required"));
        assert!(parse(&json!({"binary": "a.dll", "address": "main+4"})).unwrap_err().contains("hexadecimal"));
    }

    #[test]
    fn relative_paths_are_the_agents_folder() {
        let cwd = std::env::temp_dir().join("worktree");
        assert_eq!(in_cwd("bin/app.exe", &cwd), cwd.join("bin/app.exe").to_string_lossy());
        let absolute = std::env::temp_dir().join("tool.dll").to_string_lossy().into_owned();
        assert_eq!(in_cwd(&absolute, &cwd), absolute);
        let id = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
        assert_eq!(in_cwd(id, &cwd), id, "an ID is no path");
    }

    #[test]
    fn the_agent_hears_what_the_user_sees() {
        let facts = ImportFacts { format: "PE".into(), architecture: "x64".into(), entry: None, image_base: None, size: None };
        let place = Place { function: Some(0x100001300), address: Some(0x100001320), name: Some("parse_header".into()) };
        assert_eq!(
            shown_text("app.exe", Some("abc"), Some(&facts), &place),
            "The user's Binary view shows 0x100001320 in parse_header (0x100001300) of app.exe (PE x64). binary_id: abc"
        );
        let start = Place { function: Some(0x10), address: Some(0x10), name: None };
        assert_eq!(shown_text("a.so", None, None, &start), "The user's Binary view shows the function at 0x10 of a.so.");
        let data = Place { function: None, address: Some(0x20), name: None };
        assert_eq!(shown_text("a.so", None, None, &data), "The user's Binary view shows 0x20 of a.so, outside any function found.");
    }
}
