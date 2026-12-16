//! Which task wrote which revision of a binary's annotations, read from
//! the tasks' transcripts: an agent reaches Zword through dove's built-in
//! `zword` server (directly or through Zword's `invoke_tool` gateway), and
//! the reply of every call that writes annotations names the binary and
//! the revision it saved. Those revisions are the task's; so is an entry
//! whose `author` is the task's session ID.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use dove_agent::{
    mcp::mcp_tool_name,
    permissions::binary::{SERVER, target},
};
use dove_agents::{Item, ItemId, McpCard, ToolCall, ToolCard, ToolStatus};
use dove_binary::wire::{
    annotations::{WRITING_TOOLS, written_revision},
    common::parse_address,
};
use gpui_kit::*;
use serde_json::Value;

use super::model::{Attribution, Writer};
use crate::{kit::Role, pages::changes::review::step_before, tasks};

/// What the tasks of a project wrote to one binary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Written {
    pub attribution: Attribution,
    /// The paths the calls named (absolute), for the binary's name and
    /// folder when it is not open.
    pub paths: Vec<PathBuf>,
}

/// What the tasks of a project wrote.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scan {
    /// By binary ID.
    pub binaries: HashMap<String, Written>,
    /// The tasks' session IDs: an entry with one as its author is that
    /// task's, in any binary.
    pub authors: HashMap<String, Writer>,
}

impl Scan {
    /// Who wrote what in `binary`.
    pub fn attribution(&self, binary: &str) -> Attribution {
        let mut attribution = self.binaries.get(binary).map(|written| written.attribution.clone()).unwrap_or_default();
        attribution.authors.extend(self.authors.iter().map(|(author, writer)| (author.clone(), writer.clone())));
        attribution
    }
}

/// What every task of the project at `root` wrote.
pub fn scan(root: &Path, cx: &App) -> Scan {
    let mut scan = Scan::default();
    let written = &mut scan.binaries;
    for task in tasks::tasks_of(Some(root), cx) {
        let lead = task.session.read(cx);
        let id = task.session.entity_id();
        let own = Writer { task: id, agent: tasks::LEAD_NAME.into(), role: Role::Worker, step: None };
        scan_items(lead.items(), lead.cwd(), &own, written);
        for agent in lead.subagents() {
            let Some(worker) = lead.worker_session(&agent.id).or_else(|| lead.worker_session(&agent.name)) else { continue };
            let writer = Writer {
                task: id,
                agent: tasks::agent_name(lead, &agent.id),
                role: Role::of_agent(agent.agent.as_deref().unwrap_or("worker")),
                step: None,
            };
            let worker = worker.read(cx);
            scan_items(worker.items(), worker.cwd(), &writer, written);
        }
        if let Some(session_id) = lead.session_id() {
            scan.authors.insert(session_id.to_string(), own.clone());
        }
    }
    scan
}

fn scan_items(items: &[Item], cwd: &Path, writer: &Writer, written: &mut HashMap<String, Written>) {
    for (ix, item) in items.iter().enumerate() {
        let Item::Tool(call) = item else { continue };
        if call.status != ToolStatus::Done {
            continue;
        }
        let Some((tool, args)) = zword_call(call) else { continue };
        if !WRITING_TOOLS.contains(&tool.as_str()) {
            continue;
        }
        let Some((binary, revision)) = reply(call).as_ref().and_then(written_revision) else { continue };
        let entry = written.entry(binary).or_default();
        entry.attribution.revisions.insert(revision, Writer { step: step_before(&items[..ix]), ..writer.clone() });
        if let Some(path) = args.get("path").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()) {
            let path = cwd.join(path);
            if !entry.paths.contains(&path) {
                entry.paths.push(path);
            }
        }
    }
}

/// A task's call of the engine's debugger that finished. The engine keeps
/// one connection per binary for the Binary view and the agents alike, so
/// the view follows the session the call opened, ran or read (frame C3).
#[derive(Clone, Debug, PartialEq)]
pub struct DebugCall {
    /// The transcript's session and the call: each is followed once.
    pub id: (EntityId, ItemId),
    /// The binary it named: its file (absolute) or its ID.
    pub path: Option<PathBuf>,
    pub binary_id: Option<String>,
    /// The run-time address of the memory it read.
    pub memory: Option<u64>,
}

/// The finished debugger calls of every task of the project at `root`, in
/// transcript order.
pub fn debug_calls(root: &Path, cx: &App) -> Vec<DebugCall> {
    let mut calls = Vec::new();
    for task in tasks::tasks_of(Some(root), cx) {
        let lead = task.session.read(cx);
        debug_items(task.session.entity_id(), lead.items(), lead.cwd(), &mut calls);
        for agent in lead.subagents() {
            let Some(worker) = lead.worker_session(&agent.id).or_else(|| lead.worker_session(&agent.name)) else { continue };
            let id = worker.entity_id();
            let worker = worker.read(cx);
            debug_items(id, worker.items(), worker.cwd(), &mut calls);
        }
    }
    calls
}

fn debug_items(session: EntityId, items: &[Item], cwd: &Path, calls: &mut Vec<DebugCall>) {
    for item in items {
        let Item::Tool(call) = item else { continue };
        if !matches!(call.status, ToolStatus::Done | ToolStatus::Failed) {
            continue;
        }
        let Some((tool, args)) = zword_call(call) else { continue };
        if !tool.starts_with("debug_") {
            continue;
        }
        let path = args.get("path").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()).map(|path| cwd.join(path));
        let binary_id = args.get("binary_id").and_then(Value::as_str).map(str::to_owned);
        let memory = (tool == "debug_read" && args["what"] == "memory").then(|| parse_address(&args["address"])).flatten();
        calls.push(DebugCall { id: (session, call.id.clone()), path, binary_id, memory });
    }
}

/// The Zword tool a call ran and its arguments (a gateway call as the tool
/// it names), when it is a call of the built-in server.
pub fn zword_call(call: &ToolCall) -> Option<(String, Value)> {
    let (mcp_name, card_args) = match &call.card {
        Some(ToolCard::Mcp(McpCard::Call { server, mcp_name, arguments, .. })) => {
            if server != SERVER {
                return None;
            }
            let args = arguments
                .iter()
                .map(|argument| {
                    let value = match serde_json::from_str::<Value>(&argument.value) {
                        Ok(parsed) if parsed.is_object() || parsed.is_array() || parsed.is_number() => parsed,
                        _ => Value::String(argument.value.clone()),
                    };
                    (argument.name.clone(), value)
                })
                .collect();
            (mcp_name.clone(), Value::Object(args))
        }
        Some(_) => return None,
        None => {
            let head = call.title.split(": ").next().unwrap_or_default().trim();
            let prefix = mcp_tool_name(SERVER, "x");
            let own = head.strip_prefix(prefix.strip_suffix('x').unwrap_or(&prefix))?;
            (own.to_owned(), Value::Null)
        }
    };
    let args = call.input.clone().filter(Value::is_object).unwrap_or(card_args);
    Some(target(&mcp_name, &args))
}

/// The reply document in a call's output: Zword's JSON as sent, or inside
/// the fence dove puts around structured content.
fn reply(call: &ToolCall) -> Option<Value> {
    let output = call.output.trim();
    let body = match output.strip_prefix("```") {
        Some(fenced) => {
            let inner = fenced.split_once('\n').map_or("", |(_, rest)| rest);
            inner.split_once("\n```").map_or(inner, |(json, _)| json)
        }
        None => output,
    };
    serde_json::from_str::<Value>(body.trim()).ok().filter(Value::is_object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_agents::{McpArgument, ToolKind};
    use serde_json::json;

    fn call(card: Option<McpCard>, input: Option<Value>, output: &str) -> Item {
        Item::Tool(ToolCall {
            id: "c".into(),
            kind: ToolKind::Other,
            title: "mcp__zword_invoke_tool".into(),
            status: ToolStatus::Done,
            output: output.into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: card.map(ToolCard::Mcp),
            input,
            exit: None,
        })
    }

    #[test]
    fn a_tasks_annotate_call_attributes_the_revision_it_saved() {
        let id = "ab".repeat(32);
        let reply = json!({"status": "applied", "binary_id": id, "revision": 4}).to_string();
        let gateway = json!({"name": "annotate", "arguments": {"path": "bin/sample.exe", "edits": []}});
        let read = json!({"name": "decompile", "arguments": {"path": "bin/sample.exe"}});
        let items = vec![
            call(None, Some(read), &json!({"status": "complete", "binary_id": id, "revision": 9}).to_string()),
            call(None, Some(gateway), &format!("```json\n{reply}\n```")),
            call(
                Some(McpCard::Call {
                    server: "github".into(),
                    mcp_name: "annotate".into(),
                    arguments: vec![McpArgument { name: "x".into(), value: "1".into() }],
                    signed_in: false,
                }),
                None,
                &reply.replace(":4", ":5"),
            ),
        ];
        let writer = Writer { task: EntityId::from(1u64), agent: "Worker".into(), role: Role::Worker, step: None };
        let mut written = HashMap::new();
        scan_items(&items, Path::new("/p"), &writer, &mut written);
        let binary = &written[&id];
        assert_eq!(binary.attribution.revisions.keys().collect::<Vec<_>>(), [&4], "a read and another server's call write nothing");
        assert_eq!(binary.paths, [Path::new("/p").join("bin/sample.exe")]);
    }

    /// A patch set lives in the annotations: the agent's patch is read
    /// again like its names, so the Binary view opens its draft (C4).
    #[test]
    fn a_tasks_patch_call_is_a_write() {
        let id = "cd".repeat(32);
        let patch = json!({"name": "patch", "arguments": {"path": "bin/notepad.exe", "set": "default-utf8", "ops": []}});
        let reply = json!({"status": "applied", "binary_id": id, "set": {"name": "default-utf8"}, "annotation_revision": 2});
        let items = vec![call(None, Some(patch), &reply.to_string())];
        let writer = Writer { task: EntityId::from(1u64), agent: "Worker".into(), role: Role::Worker, step: None };
        let mut written = HashMap::new();
        scan_items(&items, Path::new("/p"), &writer, &mut written);
        assert_eq!(written[&id].attribution.revisions.keys().collect::<Vec<_>>(), [&2]);
    }
}
