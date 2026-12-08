//! Report to you (flow-design.md §3.7) and the templates tool nodes and
//! destinations fill in (§3.6): once the run settles, the report's content
//! (Full, or a Summary the light model condenses), its chat item and its MCP
//! destinations, filtered by the outcome; a Test run previews what it would
//! post. Owned by the interpreter slice.

use std::{collections::HashMap, ops::ControlFlow, process::Command as Process, time::Duration};

use dove_agent_model::{Event, FlowEvent, Item, NoticeLevel, NodeState, RunOutcome};
use dove_flow::{Destination, ReportContent, ReportWhen};
use dove_llm::{AbortSignal, Context, Json, Message, StopReason, StreamEvent, StreamOptions, UserMessage, price};
use serde_json::Map;

use super::{FlowRun, NodePath, Payload, RunMode, budget::usd, run::{RunReport, tail}};
use crate::{
    agent_loop::{now_ms, text_of},
    approval::Policy,
    mcp::mcp_tool_name,
    tools::{AskAnswer, AskQuestion, EditStore, ToolCx, ToolUi},
};

/// The summary's length cap (characters).
const SUMMARY_CHARS: usize = 1200;

/// What templates (`{summary}`, `{status}`…) fill in.
#[derive(Clone, Debug, Default)]
pub(super) struct Vars(HashMap<&'static str, String>);

impl Vars {
    /// What a tool node knows: the run so far and its `input`.
    pub fn of_input(run: &FlowRun, input: &Payload) -> Self {
        let mut vars = Self::base(run);
        vars.0.insert("input", input.text.trim().to_owned());
        vars.0.insert("result", input.text.trim().to_owned());
        vars
    }

    fn base(run: &FlowRun) -> Self {
        let mut vars = HashMap::new();
        vars.insert("task", run.payload.text.trim().to_owned());
        vars.insert("flow", run.compiled.flow.name.clone());
        let project = run.cx.cwd.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        vars.insert("project", project);
        vars.insert("branch", git(&run.cx.cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default());
        vars.insert("cost", usd(run.budget().spent()));
        vars.insert("duration", duration(run.elapsed()));
        let data = run.payload.data.as_ref();
        let number = |key: &str| {
            data.and_then(|data| data.get(key)).map(|value| match value {
                Json::String(text) => text.clone(),
                other => other.to_string(),
            })
        };
        let url = data.and_then(|data| data.get("url").or_else(|| data.get("prUrl"))).and_then(Json::as_str).map(str::to_owned);
        vars.insert("pr", number("pr").unwrap_or_default());
        vars.insert("pr_url", url.unwrap_or_default());
        // On issue's run: the issue's number (`gh issue edit {issue} …`).
        vars.insert("issue", number("issue").unwrap_or_default());
        Self(vars)
    }
}

/// `text` with every `{name}` it knows filled in; others stay as written.
pub(super) fn render(text: &str, vars: &Vars) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if vars.0.contains_key(&after[..close]) => {
                out.push_str(&vars.0[&after[..close]]);
                rest = &after[close + 1..];
            },
            _ => {
                out.push('{');
                rest = after;
            },
        }
    }
    out.push_str(rest);
    out
}

/// Arguments with their string values rendered (nested ones too).
pub(super) fn render_args(args: &Map<String, Json>, vars: &Vars) -> Map<String, Json> {
    fn walk(value: &Json, vars: &Vars) -> Json {
        match value {
            Json::String(text) => Json::String(render(text, vars)),
            Json::Array(items) => Json::Array(items.iter().map(|item| walk(item, vars)).collect()),
            Json::Object(map) => Json::Object(map.iter().map(|(key, value)| (key.clone(), walk(value, vars))).collect()),
            other => other.clone(),
        }
    }
    args.iter().map(|(key, value)| (key.clone(), walk(value, vars))).collect()
}

/// One request to the light model (`@runner`, else the lead's): its text.
/// What it cost is charged to the run.
pub(super) fn light(run: &FlowRun, system: &str, user: &str, abort: &AbortSignal) -> Result<String, String> {
    light_as(run, "", system, user, abort)
}

/// [`light`] on the model `selector` names (blank: the light one).
pub(super) fn light_as(run: &FlowRun, selector: &str, system: &str, user: &str, abort: &AbortSignal) -> Result<String, String> {
    let shared = &run.cx.shared;
    let anchor = run.spawner.get().and_then(|spawner| spawner.model.clone());
    let picked = Some(selector.trim()).filter(|selector| !selector.is_empty()).and_then(|selector| shared.resolve_model_for(selector, anchor.as_ref()));
    let (model, _) = picked
        .or_else(|| shared.resolve_model_for("@runner", anchor.as_ref()))
        .or_else(|| anchor.clone().map(|model| (model, None)))
        .or_else(|| shared.lead_model())
        .ok_or("No model is available for the flow's own requests.")?;
    let auth = match shared.creds.resolve(&model.provider) {
        Ok(Some(auth)) => auth,
        Ok(None) => return Err(format!("No credential for {}.", model.provider)),
        Err(error) => return Err(format!("Can't load the credential for {}: {error:#}", model.provider)),
    };
    let provider = shared.providers.get(model.api).ok_or_else(|| format!("No provider speaks {:?}.", model.api))?;
    let context = Context {
        system: vec![system.to_owned()],
        messages: vec![Message::User(UserMessage {
            content: vec![dove_llm::Content::Text { text: user.to_owned(), text_signature: None }],
            timestamp: now_ms(),
        })],
        tools: Vec::new(),
    };
    let options = StreamOptions { max_tokens: Some(2048), abort: abort.clone(), ..StreamOptions::default() };
    let mut reply = None;
    provider.stream(&model, &context, &options, &auth, &mut |event| {
        if let StreamEvent::Done(message) = event {
            reply = Some(message);
        }
        ControlFlow::Continue(())
    });
    let mut message = reply.ok_or("The model sent no answer.")?;
    if message.usage.cost.total == 0.0 {
        price(&model, &mut message.usage);
    }
    run.charge(None, message.usage.cost.total);
    if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
        return Err(message.error_message.unwrap_or_else(|| "The request failed.".to_owned()));
    }
    Ok(text_of(&message.content))
}

/// The run settled with `outcome`: Report to you runs (chat, destinations)
/// and its content is kept for the chat's answer and the next run.
pub(super) fn report(run: &FlowRun, outcome: &RunOutcome) -> RunReport {
    let reports: Vec<(NodePath, dove_flow::ReportNode)> =
        run.report_nodes().map(|(path, node)| (path, node.clone())).collect();
    let posts = reports.iter().any(|(_, node)| node.destinations.iter().any(|dest| dest.enabled));
    // The built-in flow reports nothing but its lead's answer: nothing to gather.
    let quiet = run.mode() == RunMode::Entry && run.compiled.is_builtin() && !posts;
    let full = if quiet { String::new() } else { full_report(run, outcome) };
    let wanted = |when: ReportWhen| match when {
        ReportWhen::Always => true,
        ReportWhen::OnSuccess => *outcome == RunOutcome::Success,
        ReportWhen::OnFailure => *outcome != RunOutcome::Success,
    };
    let summary = match run.mode() {
        // The entry agent's answer is the summary: no extra request.
        RunMode::Entry => run.entry_answer().unwrap_or_default(),
        // The conductor's answer in the chat.
        RunMode::Conductor => summarize(run, &full),
    };
    let mut vars = Vars::default();
    if posts {
        vars = Vars::base(run);
        vars.0.insert("status", status(outcome));
        vars.0.insert("summary", summary.clone());
        vars.0.insert("report", full.clone());
        let results = reports.first().map(|(path, _)| run.arrived(path, "results")).unwrap_or_default();
        let last = results.last().map(|payload| payload.text.trim().to_owned()).unwrap_or_default();
        vars.0.insert("result", last.clone());
        vars.0.insert("input", last);
    }

    for (path, node) in &reports {
        let reached = run.reached_report(path);
        if !wanted(node.when) {
            run.set_node(path, NodeState::Skipped, Some(format!("not reported: the run {}", status(outcome))));
            continue;
        }
        run.set_node(path, NodeState::Running, None);
        // The built-in flow is today's Flock: its lead's answer is the whole report.
        if node.chat && run.mode() == RunMode::Entry && !run.compiled.is_builtin() {
            run.ui(Event::ItemAdded(Item::Notice { id: run.item_id(), level: NoticeLevel::Info, text: chat_report(run, path, outcome) }));
        }
        for dest in &node.destinations {
            if !dest.enabled || !wanted(dest.when.unwrap_or(node.when)) {
                continue;
            }
            let mut vars = vars.clone();
            if dest.content == ReportContent::Full {
                vars.0.insert("summary", full.clone());
            }
            deliver(run, dest, &vars);
        }
        let detail = if reached { None } else { Some("the run ended before it got here".to_owned()) };
        run.set_node(path, NodeState::Done, detail);
    }
    let summary = if summary.trim().is_empty() { tail(&full, SUMMARY_CHARS).to_owned() } else { summary };
    RunReport { outcome: outcome.clone(), summary, full }
}

/// Every result that reached Report, the change in the tree and the cost.
fn full_report(run: &FlowRun, outcome: &RunOutcome) -> String {
    let mut out = format!("# {} — {}\n", run.compiled.flow.name, status(outcome));
    for (path, _) in run.report_nodes() {
        for payload in run.arrived(&path, "results") {
            let from = payload.from.as_ref().map_or_else(|| "Result".to_owned(), |from| run.title(from));
            out.push_str(&format!("\n## {from}\n{}\n", payload.text.trim()));
        }
    }
    if let Some(answer) = run.entry_answer().filter(|answer| !answer.trim().is_empty()) {
        let entry = run.compiled.entry.as_ref().map_or_else(|| "Answer".to_owned(), |entry| run.title(entry));
        if !out.contains(answer.trim()) {
            out.push_str(&format!("\n## {entry}\n{}\n", answer.trim()));
        }
    }
    if let Some(changes) = git(&run.cx.cwd, &["diff", "--shortstat"]).filter(|changes| !changes.is_empty()) {
        out.push_str(&format!("\nChanges: {changes}\n"));
    }
    out.push_str(&format!("\nCost: {} · {}\n", usd(run.budget().spent()), duration(run.elapsed())));
    out
}

/// The compact chat item of entry mode: results per node, changes, cost.
fn chat_report(run: &FlowRun, path: &NodePath, outcome: &RunOutcome) -> String {
    let mut out = format!("Report · {} — {}", run.compiled.flow.name, status(outcome));
    for payload in run.arrived(path, "results") {
        let from = payload.from.as_ref().map_or_else(|| "Result".to_owned(), |from| run.title(from));
        out.push_str(&format!("\n• {from}: {}", super::run::first_line(&payload.text, "done")));
    }
    if let Some(changes) = git(&run.cx.cwd, &["diff", "--shortstat"]).filter(|changes| !changes.is_empty()) {
        out.push_str(&format!("\n• Changes: {changes}"));
    }
    out.push_str(&format!("\n• Cost: {} · {}", usd(run.budget().spent()), duration(run.elapsed())));
    out
}

/// The light model condenses the full report; the full report's tail when it can't.
fn summarize(run: &FlowRun, full: &str) -> String {
    let system = "Condense this report of an automated agent run into at most 1,200 characters of plain markdown for \
                  the person who started it: what was done, what failed, what is left. No preamble.";
    match light(run, system, tail(full, 60_000), &AbortSignal::default()) {
        Ok(summary) if !summary.trim().is_empty() => {
            let summary = summary.trim();
            if summary.chars().count() > SUMMARY_CHARS {
                format!("{}…", summary.chars().take(SUMMARY_CHARS - 1).collect::<String>())
            } else {
                summary.to_owned()
            }
        },
        Ok(_) => tail(full, SUMMARY_CHARS).to_owned(),
        Err(error) => {
            log::warn!("flow report summary: {error}");
            tail(full, SUMMARY_CHARS).to_owned()
        },
    }
}

/// Post to one MCP destination (or preview it in a Test run).
fn deliver(run: &FlowRun, dest: &Destination, vars: &Vars) {
    let args = render_args(&dest.args, vars);
    let label = destination_label(dest, &args);
    let text = ["text", "body", "description", "message", "content"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Json::as_str))
        .map(str::to_owned)
        .unwrap_or_else(|| Json::Object(args.clone()).to_string());
    let name = mcp_tool_name(&dest.server, &dest.tool);
    let policy = run.spawner.get().map_or_else(|| run.cx.shared.settings.approval.clone(), |spawner| spawner.policy.clone());
    let reported = |ok: bool, preview: bool, detail: String| {
        run.event(FlowEvent::Reported { run: run.id.clone(), destination: label.clone(), ok, preview, detail });
    };
    if policy.per_tool.get(&name) == Some(&Policy::Deny) {
        let detail = format!("{name} is denied by your approval settings.");
        run.ui(Event::ItemAdded(Item::Notice { id: run.item_id(), level: NoticeLevel::Warning, text: format!("{label}: {detail}") }));
        reported(false, false, detail);
        return;
    }
    if !run.cx.post {
        run.ui(Event::ItemAdded(Item::Notice { id: run.item_id(), level: NoticeLevel::Info, text: format!("Would post to {label}: {text}") }));
        reported(true, true, text);
        return;
    }
    let Some(hub) = run.cx.shared.mcp.clone() else {
        let detail = format!("{} isn't set up for this project", server_name(&dest.server));
        run.ui(Event::ItemAdded(Item::Notice { id: run.item_id(), level: NoticeLevel::Warning, text: format!("{label}: {detail}") }));
        reported(false, false, detail);
        return;
    };
    let artifacts = run.cx.shared.agent_dir.join("artifacts");
    let snapshots = EditStore::new();
    let abort = AbortSignal::default();
    let checks = crate::tools::bash::CheckRuns::default();
    let item_id = run.item_id();
    let cx = ToolCx {
        cwd: &run.cx.cwd,
        call_id: &item_id,
        item_id: &item_id,
        agent: Some("Report to you"),
        abort: &abort,
        progress: &|_| {},
        card: &|_| {},
        snapshots: &snapshots,
        ui: &NoUi,
        spawner: None,
        artifacts_dir: &artifacts,
        agent_dir: &run.cx.shared.agent_dir,
        env: &[],
        scratch: None,
        after: None,
        checks: &checks,
    };
    let output = hub.call_tool(&dest.server, &dest.tool, Json::Object(args), &cx);
    let detail = text_of(&output.content);
    if output.is_error {
        let reason = detail.trim().trim_start_matches("Error:").trim();
        run.ui(Event::ItemAdded(Item::Notice {
            id: run.item_id(),
            level: NoticeLevel::Warning,
            text: format!("{}: {}", server_name(&dest.server), super::run::first_line(reason, "couldn't post")),
        }));
    }
    reported(!output.is_error, false, detail);
}

struct NoUi;

impl ToolUi for NoUi {
    fn ask(&self, _questions: Vec<AskQuestion>) -> Option<Vec<AskAnswer>> {
        None
    }
}

/// "Slack #eng-builds", "Linear ENG".
fn destination_label(dest: &Destination, args: &Map<String, Json>) -> String {
    let target = ["channel", "team", "repo", "to", "project"].iter().find_map(|key| args.get(*key).and_then(Json::as_str));
    match target {
        Some(target) => format!("{} {target}", server_name(&dest.server)),
        None => format!("{} · {}", server_name(&dest.server), dest.tool),
    }
}

/// `slack` → `Slack`.
fn server_name(server: &str) -> String {
    let mut chars = server.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// "succeeded", "failed: …", "was stopped".
fn status(outcome: &RunOutcome) -> String {
    match outcome {
        RunOutcome::Success => "succeeded".to_owned(),
        RunOutcome::Failure(reason) => format!("failed: {reason}"),
        RunOutcome::Stopped => "was stopped".to_owned(),
    }
}

/// `1m 12s`, `8s`.
fn duration(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 60 { format!("{}m {}s", secs / 60, secs % 60) } else { format!("{secs}s") }
}

/// `git <args>` in `cwd`, trimmed; `None` outside a repository.
fn git(cwd: &std::path::Path, args: &[&str]) -> Option<String> {
    let output = Process::new("git").args(args).current_dir(cwd).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn labels_and_durations() {
        let dest = Destination {
            server: "slack".into(),
            tool: "post_message".into(),
            args: Map::new(),
            content: ReportContent::Summary,
            enabled: true,
            when: None,
        };
        let mut args = Map::new();
        args.insert("channel".into(), Json::String("#eng-builds".into()));
        assert_eq!(destination_label(&dest, &args), "Slack #eng-builds");
        assert_eq!(destination_label(&dest, &Map::new()), "Slack · post_message");
        assert_eq!(duration(Duration::from_secs(72)), "1m 12s");
        assert_eq!(duration(Duration::from_secs(8)), "8s");
        assert_eq!(status(&RunOutcome::Failure("x".into())), "failed: x");
    }
}
