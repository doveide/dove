//! Tool nodes (flow-design.md §3.6): Run command, Run tests, Build, Commit
//! and MCP tool call the engine's own tools (`bash`, `build`, the MCP hub)
//! with a [`ToolCx`] the run builds, approved by the session's policy, each
//! shown as a tool item in the chat. Owned by the interpreter slice.

use std::{
    path::Path,
    process::Command as Process,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use dove_agent_model::{Event, NodeState, ToolCall, ToolCard, ToolKind, ToolStatus};
use dove_flow::{CommitMessage, NodeKind};
use dove_llm::{AbortSignal, Json};
use serde_json::{Map, json};

use super::{
    FlowRun, NodePath, Payload, control, report,
    run::{first_line, tail},
};
use crate::{
    approval::{ALLOW_ALWAYS, ALLOW_ONCE, Decision, approval_request},
    mcp::mcp_tool_name,
    tools::{AskAnswer, AskQuestion, EditStore, Tier, Tool, ToolCx, ToolOutput, ToolTier, ToolUi},
};

/// What a tool node keeps of its output for the next node (the tail).
const OUTPUT_CHARS: usize = 16_000;

/// Tool nodes run headless: nobody answers `ask`.
struct NoUi;

impl ToolUi for NoUi {
    fn ask(&self, _questions: Vec<AskQuestion>) -> Option<Vec<AskAnswer>> {
        None
    }
}

/// Run the tool node `path` of `kind` on `token` in `cwd`; the outputs that
/// fire: `yes`/`no` (Run tests, Build) or `then`/`failed`, and `output`.
pub(super) fn run(run: &FlowRun, path: &NodePath, kind: &NodeKind, token: &Payload, cwd: &Path, abort: &AbortSignal) -> Vec<(String, Payload)> {
    let input = run.latest(path, "input").unwrap_or_else(|| token.clone());
    let title = run.title(path);
    run.set_node(path, NodeState::Running, None);
    let (ok, text, data) = match kind {
        NodeKind::RunCommand { command, timeout_secs, .. } => {
            let command = report::render(command, &report::Vars::of_input(run, &input));
            let mut args = json!({ "command": command });
            if let Some(timeout) = timeout_secs {
                args["timeout"] = json!(timeout);
            }
            call(run, &title, "bash", args, cwd, abort)
        },
        NodeKind::RunTests { filter, .. } => {
            let mut args = json!({ "op": "test" });
            if let Some(filter) = filter.as_deref().filter(|filter| !filter.trim().is_empty()) {
                args["filter"] = json!(filter);
            }
            call(run, &title, "build", args, cwd, abort)
        },
        NodeKind::Build { check_only, .. } => {
            call(run, &title, "build", json!({ "op": if *check_only { "check" } else { "build" } }), cwd, abort)
        },
        NodeKind::Commit { message, push } => commit(run, &title, message, *push, &input, cwd, abort),
        NodeKind::McpTool { server, tool, args, .. } => mcp(run, &title, server, tool, args, &input, cwd, abort),
        _ => (false, format!("{title} isn't a tool node"), None),
    };
    let detail = first_line(&text, if ok { "done" } else { "failed" });
    if ok {
        run.set_node(path, NodeState::Done, Some(detail));
    } else {
        run.set_node(path, NodeState::Failed(detail.as_str().into()), None);
    }
    let output = Payload { from: Some(path.clone()), text: tail(&text, OUTPUT_CHARS).to_owned(), data, files: Vec::new(), ok: Some(ok) };
    let checks = matches!(kind, NodeKind::RunTests { .. } | NodeKind::Build { .. });
    let (pass, fail) = if checks { ("yes", "no") } else { ("then", "failed") };
    let port = if ok { pass } else { fail };
    if !ok && !run.hops(path, fail).iter().any(|hop| hop.kind == dove_flow::WireKind::RunsNext) {
        run.fail(format!("{title}: {}", first_line(&text, "failed")));
    }
    vec![("output".to_owned(), output.clone()), (port.to_owned(), output)]
}

/// Call the session's tool `name` with `args` as `title`: approved, shown,
/// run. `(passed, output text, structured output)`.
fn call(run: &FlowRun, title: &str, name: &str, args: Json, cwd: &Path, abort: &AbortSignal) -> (bool, String, Option<Json>) {
    let Some(tool) = run.cx.shared.local_tools().into_iter().find(|tool| tool.spec().name == name) else {
        return (false, format!("The `{name}` tool isn't available in this session."), None);
    };
    let item = Item::new(run, title, ToolKind::Execute);
    if let Err(error) = approve(run, name, &tool.tier_in(&args, cwd), title, approval_detail(&args), &item.call.id, abort) {
        item.finish(run, false, &error, None);
        return (false, error, None);
    }
    let output = run_tool(run, &*tool, args, title, &item, cwd, abort);
    let text = crate::agent_loop::text_of(&output.content);
    item.finish(run, !output.is_error, &text, output.details.card.clone());
    (!output.is_error, text, None)
}

/// Run `tool` now (it was approved) with a context of the run's.
fn run_tool(run: &FlowRun, tool: &dyn Tool, args: Json, title: &str, item: &Item, cwd: &Path, abort: &AbortSignal) -> ToolOutput {
    let spawner = run.spawner.get();
    let fallback_store;
    let snapshots: &EditStore = match spawner {
        Some(spawner) => &spawner.snapshots,
        None => {
            fallback_store = EditStore::new();
            &fallback_store
        },
    };
    let artifacts = spawner.map_or_else(|| run.cx.shared.agent_dir.join("artifacts"), |spawner| spawner.artifacts_dir.clone());
    let progress = |text: &str| item.progress(run, text);
    let card = |card: ToolCard| item.card(run, card);
    let checks = crate::tools::bash::CheckRuns::default();
    let cx = ToolCx {
        cwd,
        call_id: &item.call.id,
        item_id: &item.call.id,
        agent: Some(title),
        abort,
        progress: &progress,
        card: &card,
        snapshots,
        ui: &NoUi,
        spawner: None,
        artifacts_dir: &artifacts,
        agent_dir: &run.cx.shared.agent_dir,
        env: &[],
        scratch: spawner.map(|spawner| &spawner.scratch),
        after: None,
        checks: &checks,
    };
    tool.run(args, &cx)
}

/// Commit: `git add -A`, then a commit with the templated message or one
/// the light model writes from the staged diff and the run's results;
/// optionally a push. Approved as a command (exec tier).
fn commit(
    run: &FlowRun,
    title: &str,
    message: &CommitMessage,
    push: bool,
    input: &Payload,
    cwd: &Path,
    abort: &AbortSignal,
) -> (bool, String, Option<Json>) {
    let item = Item::new(run, title, ToolKind::Execute);
    let command = if push { "git add -A && git commit && git push" } else { "git add -A && git commit" };
    let tier = ToolTier { tier: Tier::Exec, override_reason: None };
    if let Err(error) = approve(run, "bash", &tier, title, Some(command.to_owned()), &item.call.id, abort) {
        item.finish(run, false, &error, None);
        return (false, error, None);
    }
    let git = |args: &[&str]| -> Result<String, String> {
        let output = Process::new("git").args(args).current_dir(cwd).output().map_err(|error| format!("can't run git: {error}"))?;
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        if output.status.success() { Ok(text) } else { Err(text.trim().to_owned()) }
    };
    let result = (|| -> Result<String, String> {
        git(&["add", "-A"])?;
        let staged = git(&["diff", "--staged", "--stat"])?;
        if staged.trim().is_empty() {
            return Err("Nothing to commit: the working tree has no changes.".to_owned());
        }
        let message = match message {
            CommitMessage::Template { text } => report::render(text, &report::Vars::of_input(run, input)),
            CommitMessage::Written => written_message(run, &staged, input, abort),
        };
        let message = if message.trim().is_empty() { format!("{}: changes", run.compiled.flow.name) } else { message };
        item.progress(run, &format!("{}\n", first_line(&message, "")));
        git(&["commit", "-m", message.trim()])?;
        let head = git(&["log", "-1", "--format=%h %s"])?;
        if push {
            let pushed = git(&["push"])?;
            item.progress(run, &pushed);
        }
        Ok(head.trim().to_owned())
    })();
    match result {
        Ok(head) => {
            item.finish(run, true, &head, None);
            let (hash, subject) = head.split_once(' ').unwrap_or((&head, ""));
            (true, head.clone(), Some(json!({ "commit": hash, "subject": subject })))
        },
        Err(error) => {
            item.finish(run, false, &error, None);
            (false, error, None)
        },
    }
}

/// A commit message the light model writes; the flow's name when it can't.
fn written_message(run: &FlowRun, staged: &str, input: &Payload, abort: &AbortSignal) -> String {
    let system = "Write a git commit message for the staged change: a subject line of at most 72 characters in the \
                  imperative mood, then a blank line and at most five short lines of body when they help. Answer with \
                  the message only.";
    let user = format!("Staged:\n{}\n\nWhat the agents reported:\n{}", tail(staged, 6000), tail(input.text.trim(), 8000));
    report::light(run, system, &user, abort).unwrap_or_else(|error| {
        log::warn!("flow commit message: {error}");
        format!("{}: changes", run.compiled.flow.name)
    })
}

/// MCP tool: `server`'s `tool` with string arguments rendered as templates.
#[allow(clippy::too_many_arguments)]
fn mcp(
    run: &FlowRun,
    title: &str,
    server: &str,
    tool: &str,
    args: &Map<String, Json>,
    input: &Payload,
    cwd: &Path,
    abort: &AbortSignal,
) -> (bool, String, Option<Json>) {
    let Some(hub) = run.cx.shared.mcp.clone() else {
        return (false, format!("{server} isn't set up for this project (Settings › MCP)."), None);
    };
    let vars = report::Vars::of_input(run, input);
    let args = report::render_args(args, &vars);
    let name = mcp_tool_name(server, tool);
    let item = Item::new(run, title, ToolKind::Other);
    let tier = ToolTier { tier: Tier::Write, override_reason: None };
    if let Err(error) = approve(run, &name, &tier, title, Some(serde_json::to_string_pretty(&args).unwrap_or_default()), &item.call.id, abort) {
        item.finish(run, false, &error, None);
        return (false, error, None);
    }
    let output = {
        let call = HubCall { hub: &hub, server, tool };
        run_tool(run, &call, Json::Object(args), title, &item, cwd, abort)
    };
    let text = crate::agent_loop::text_of(&output.content);
    item.finish(run, !output.is_error, &text, None);
    let data = serde_json::from_str::<Json>(text.trim()).ok();
    (!output.is_error, text, data)
}

/// One hub call as a [`Tool`], so it runs with the same context as the rest.
struct HubCall<'a> {
    hub: &'a crate::mcp::McpHub,
    server: &'a str,
    tool: &'a str,
}

impl Tool for HubCall<'_> {
    fn spec(&self) -> dove_llm::ToolSpec {
        dove_llm::ToolSpec { name: mcp_tool_name(self.server, self.tool), description: String::new(), parameters: json!({}), strict: false }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Write, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        self.hub.call_tool(self.server, self.tool, args, cx)
    }
}

/// The session's policy on `tool`: allowed, denied, or asked on the desk.
pub(super) fn approve(
    run: &FlowRun,
    tool: &str,
    tier: &ToolTier,
    title: &str,
    detail: Option<String>,
    item: &Arc<str>,
    abort: &AbortSignal,
) -> Result<(), String> {
    let policy = run.spawner.get().map_or_else(|| run.cx.shared.settings.approval.clone(), |spawner| spawner.policy.clone());
    match policy.decide(tool, tier) {
        Decision::Allow => Ok(()),
        Decision::Deny(reason) => Err(reason),
        Decision::Prompt { reason } => {
            let id = format!("flow-tool-{}-{}", run.id, uuid::Uuid::now_v7());
            let approval = approval_request(&id, tool, &format!("{} wants to run {title}", run.compiled.flow.name), detail, reason.as_deref(), Some(item.clone()));
            match control::ask(run, approval, abort).as_deref() {
                Some(ALLOW_ONCE) => Ok(()),
                Some(ALLOW_ALWAYS) => {
                    policy.grant(tool);
                    Ok(())
                },
                Some(_) => Err(format!("Denied: you declined {title}.")),
                None => Err("Stopped before it was approved.".to_owned()),
            }
        },
    }
}

/// What an approval shows of a call.
fn approval_detail(args: &Json) -> Option<String> {
    args.get("command").and_then(Json::as_str).map(str::to_owned).or_else(|| Some(args.to_string()))
}

/// A tool node's item in the chat.
struct Item {
    call: ToolCall,
    started: Instant,
    output: Mutex<String>,
}

impl Item {
    fn new(run: &FlowRun, title: &str, kind: ToolKind) -> Self {
        let call = ToolCall {
            id: run.item_id(),
            kind,
            title: title.to_owned(),
            status: ToolStatus::Running,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        };
        run.ui(Event::ItemAdded(dove_agent_model::Item::Tool(call.clone())));
        Self { call, started: Instant::now(), output: Mutex::default() }
    }

    fn progress(&self, run: &FlowRun, text: &str) {
        let output = {
            let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
            output.push_str(text);
            tail(&output, OUTPUT_CHARS).to_owned()
        };
        run.ui(Event::ItemUpdated(dove_agent_model::Item::Tool(ToolCall { output, ..self.call.clone() })));
    }

    fn card(&self, run: &FlowRun, card: ToolCard) {
        let output = self.output.lock().unwrap_or_else(PoisonError::into_inner).clone();
        run.ui(Event::ItemUpdated(dove_agent_model::Item::Tool(ToolCall { output, card: Some(card), ..self.call.clone() })));
    }

    fn finish(&self, run: &FlowRun, ok: bool, text: &str, card: Option<ToolCard>) {
        let call = ToolCall {
            status: if ok { ToolStatus::Done } else { ToolStatus::Failed },
            output: tail(text, OUTPUT_CHARS).to_owned(),
            duration: Some(self.started.elapsed()),
            card,
            ..self.call.clone()
        };
        run.ui(Event::ItemUpdated(dove_agent_model::Item::Tool(call)));
    }
}
