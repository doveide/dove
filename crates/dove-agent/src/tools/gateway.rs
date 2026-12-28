//! On-demand tools. An agent's request lists the session's core tools
//! ([`CORE`]) and two more, `tools` and `tool`, that reach the rest by
//! name: their schemas stay out of every request until the agent asks.
//!
//! The list is the same for every agent of a session, lead and helpers
//! alike, schema for schema and in the same order, so they share the
//! provider's prompt cache (tools come first in it). It is fixed when an
//! agent's tools are built ([`layout`]), from the flow alone: a listed tool
//! an agent wasn't given is refused when called, with why ([`Refused`]);
//! only a subagent's `yield`, which carries its own result schema, ends
//! the list. The loop runs a `tool` call as the tool it names
//! ([`Gateway::resolve`]): approvals, guards, concurrency and the
//! transcript see that tool, not the gateway. An on-demand tool's first
//! run through `tool` brings its description along ([`Gateway::teach`]),
//! so an agent that called it without `tools` learns its arguments
//! (`browser`'s `steps`) before it spends steps guessing them.

use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex},
};

use dove_agent_model::{GATEWAY, gateway_call};
use dove_llm::{Content, Json, ToolSpec};
use serde_json::json;

use super::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, current_name, util};

/// Lists, finds and explains the on-demand tools.
pub const LIST: &str = "tools";
/// Runs one by name.
pub const RUN: &str = GATEWAY;

/// The listed tools, in their order, when the session's lead has them:
/// files, the shell, the plan, the user, handing work out and waiting on it.
pub const CORE: [&str; 11] = ["read", "write", "edit", "bash", "search", "files", "graph", "plan", "ask", "task", "wait_agents"];

/// An agent's request tools: each of `listed` (the session's list, the
/// same for all its agents) as the agent's own tool, shown with the
/// list's schema, or refused when it has none; then `tools` and `tool`
/// over the rest of `own`; then `tail` (a subagent's `yield`).
pub(crate) fn layout(listed: &[ToolSpec], own: Vec<Arc<dyn Tool>>, tail: Option<Arc<dyn Tool>>) -> (Vec<Arc<dyn Tool>>, Arc<Gateway>) {
    layout_inner(listed, own, tail, false)
}

/// [`layout`] for an unpromoted `/btw` side thread: keeps `listed` intact for
/// prompt-cache compatibility while explaining why subagent tools are off-limits.
pub(crate) fn layout_side_thread(
    listed: &[ToolSpec],
    own: Vec<Arc<dyn Tool>>,
    tail: Option<Arc<dyn Tool>>,
) -> (Vec<Arc<dyn Tool>>, Arc<Gateway>) {
    layout_inner(listed, own, tail, true)
}

fn layout_inner(
    listed: &[ToolSpec],
    own: Vec<Arc<dyn Tool>>,
    tail: Option<Arc<dyn Tool>>,
    side_thread: bool,
) -> (Vec<Arc<dyn Tool>>, Arc<Gateway>) {
    let mut on_demand = own;
    let mut direct: Vec<Arc<dyn Tool>> = Vec::with_capacity(listed.len() + 3);
    let mut refused = Vec::new();
    for spec in listed {
        let tool: Arc<dyn Tool> = match on_demand.iter().position(|tool| tool.spec().name == spec.name) {
            Some(at) => {
                let tool = on_demand.remove(at);
                if tool.spec() == *spec { tool } else { Arc::new(Presented { spec: spec.clone(), inner: tool }) }
            }
            None => {
                refused.push(spec.name.clone());
                Arc::new(Refused { spec: spec.clone(), note: refusal(&spec.name, side_thread) })
            }
        };
        direct.push(tool);
    }
    let gateway = Arc::new(Gateway { on_demand, direct: direct.clone(), refused, taught: Mutex::default() });
    direct.push(Arc::new(ListTool(gateway.clone())));
    direct.push(Arc::new(RunTool(gateway.clone())));
    direct.extend(tail);
    (direct, gateway)
}

/// Why an agent can't use a listed tool, and what to do instead.
fn refusal(name: &str, side_thread: bool) -> String {
    if side_thread {
        match name {
            "task" => {
                return "Subagents are off-limits in a `/btw` side thread: this chat runs as a single agent. \
                        Answer directly using your own tools, or let the user know they can Promote this side \
                        thread into a standalone task if they want a team."
                    .into();
            }
            "wait_agents" => {
                return "Subagents are off-limits in a `/btw` side thread: there are no subagents to wait on here.".into();
            }
            _ => {}
        }
    }
    match name {
        "write" | "edit" => "This agent can't change files (its role reads only). Say in your result what should \
                             change and where."
            .into(),
        "bash" => "This agent has no shell. Use read, search and files, and say in your result what should be run.".into(),
        "task" => "This agent can't start other agents: do the work yourself.".into(),
        "wait_agents" => "This agent has no workers to wait on.".into(),
        "ask" => "There is no one to ask from here: take the conventional choice, go on, and say in your result \
                  which you took."
            .into(),
        other => format!("`{other}` isn't available to this agent."),
    }
}

/// A listed tool this agent wasn't given: refused with why.
struct Refused {
    spec: ToolSpec,
    note: String,
}

impl Tool for Refused {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, _args: Json, _cx: &ToolCx) -> ToolOutput {
        let mut output = util::err(self.note.clone());
        output.details.error_kind = Some("not_granted");
        output
    }

    fn is_refused(&self) -> bool {
        true
    }
}

/// An agent's own tool under the list's schema (a helper's `task`, which
/// hands work to its own children, shown as its lead's).
struct Presented {
    spec: ToolSpec,
    inner: Arc<dyn Tool>,
}

impl Tool for Presented {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn tier(&self, args: &Json) -> ToolTier {
        self.inner.tier(args)
    }

    fn tier_in(&self, args: &Json, cwd: &Path) -> ToolTier {
        self.inner.tier_in(args, cwd)
    }

    fn concurrency(&self, args: &Json) -> Concurrency {
        self.inner.concurrency(args)
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        self.inner.run(args, cx)
    }

    fn delegate(&self, args: &Json) -> Option<(String, Json)> {
        self.inner.delegate(args)
    }

    fn is_refused(&self) -> bool {
        self.inner.is_refused()
    }
}

/// The tools behind `tool`, and the listed ones (`tool` runs those too).
pub(crate) struct Gateway {
    on_demand: Vec<Arc<dyn Tool>>,
    direct: Vec<Arc<dyn Tool>>,
    /// Listed tools this agent wasn't given: a call is refused as it is.
    refused: Vec<String>,
    /// On-demand tools whose description this agent has seen: shown by
    /// `tools`, or brought along by a first run.
    taught: Mutex<HashSet<String>>,
}

impl Gateway {
    /// Keeps what `previous` (the agent's gateway before its tools were
    /// rebuilt) has taught: a description comes once per agent.
    pub fn carry_taught(&self, previous: &Gateway) {
        let seen = previous.taught.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        self.taught.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).extend(seen);
    }

    /// Marks `name` as seen; whether it was new.
    fn learn(&self, name: &str) -> bool {
        self.taught.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(name.to_owned())
    }

    /// What a first run of on-demand `spec` adds to its result: the
    /// description and its argument names; `None` once seen (and for a
    /// listed tool, whose schema the request carries).
    fn teach(&self, spec: &ToolSpec) -> Option<String> {
        if !self.on_demand.iter().any(|tool| tool.spec().name == spec.name) || !self.learn(&spec.name) {
            return None;
        }
        // By name: a map's key order depends on serde_json's `preserve_order`,
        // which any crate in the build can turn on.
        let mut arguments: Vec<&str> =
            spec.parameters["properties"].as_object().into_iter().flat_map(|properties| properties.keys()).map(String::as_str).collect();
        arguments.sort_unstable();
        let mut text = format!("\n\n[`{}`, shown once on its first use: {}", spec.name, spec.description.trim());
        if !arguments.is_empty() {
            text.push_str(&format!("\nArguments: {}.", arguments.join(", ")));
        }
        text.push(']');
        Some(text)
    }

    /// The on-demand tools' names, in order.
    pub fn names(&self) -> Vec<String> {
        self.on_demand.iter().map(|tool| tool.spec().name).collect()
    }

    /// `a, b, c`, or that there are none.
    fn listing(&self) -> String {
        match self.names() {
            names if names.is_empty() => "none for this agent".to_owned(),
            names => names.join(", "),
        }
    }

    /// The on-demand tools' specs, for the system prompt's list.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.on_demand.iter().map(|tool| tool.spec()).collect()
    }

    /// An on-demand tool by its name (or an older one).
    pub fn find(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let name = current_name(name.trim());
        self.on_demand.iter().find(|tool| tool.spec().name == name).cloned()
    }

    fn find_any(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let name = current_name(name.trim());
        self.find(name).or_else(|| self.direct.iter().find(|tool| tool.spec().name == name && !matches!(name, LIST | RUN)).cloned())
    }

    /// The tool a `tool` call runs, its name and its arguments; else what
    /// is wrong with the call, saying how to make it. Any tool the agent
    /// has runs this way, `tools` too, and a `tool` call wrapped in another
    /// runs as the one inside: a call by the wrong route still does what
    /// it asks rather than fail (and fail the same way again).
    pub fn resolve(self: &Arc<Self>, args: &Json) -> Result<(Arc<dyn Tool>, String, Json), String> {
        let Some((name, inner)) = gateway_call(RUN, args) else {
            return Err(format!(
                "`tool` needs `name`, the tool to run, and `args`, its arguments: {{\"name\": \"{}\", \"args\": {{…}}}}. \
                 On demand: {}.",
                self.names().first().map_or("browser", String::as_str),
                self.listing()
            ));
        };
        match name.trim() {
            LIST => {
                let inner = if inner.is_object() { inner } else { json!({}) };
                return Ok((Arc::new(ListTool(self.clone())), LIST.into(), inner));
            }
            RUN if inner != *args => return self.resolve(&inner),
            _ => {}
        }
        let Some(tool) = self.find_any(name) else {
            return Err(format!(
                "There is no tool `{name}` for this agent. On demand: {}. `tools` with a `query` finds one by what it does.",
                self.listing()
            ));
        };
        let spec = tool.spec();
        if self.refused.contains(&spec.name) {
            return Ok((tool, spec.name, inner));
        }
        // Unwrap accidental double-enveloping where a model nests
        // `{"name": "<same>", "args": {...}}` inside `args` (observed on DeepSeek V4.1 Flash).
        let mut inner = inner;
        while let Some((nested_name, nested_args)) = gateway_call(RUN, &inner)
            && current_name(nested_name.trim()) == spec.name
            && nested_args.is_object()
            && nested_args != inner
        {
            inner = nested_args;
        }
        if !inner.is_object() {
            return Err(format!("`args` must be an object of `{}`'s arguments. Its parameters: {}", spec.name, compact(&spec.parameters)));
        }
        let missing: Vec<&str> = spec.parameters["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .filter(|key| inner.get(*key).is_none_or(Json::is_null))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "`{}` needs {} in `args`. Its parameters: {}",
                spec.name,
                missing.iter().map(|key| format!("`{key}`")).collect::<Vec<_>>().join(", "),
                compact(&spec.parameters)
            ));
        }
        Ok((tool, spec.name, inner))
    }

    fn list(&self, query: Option<&str>) -> String {
        let specs = self.specs();
        let shown: Vec<&ToolSpec> = match query.map(str::to_lowercase) {
            None => specs.iter().collect(),
            Some(query) => {
                let words: Vec<&str> = query.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| w.len() > 1).collect();
                let mut scored: Vec<(usize, &ToolSpec)> = specs
                    .iter()
                    .map(|spec| {
                        let text = format!("{} {}", spec.name, spec.description).to_lowercase();
                        (words.iter().filter(|word| text.contains(**word)).count(), spec)
                    })
                    .filter(|(score, _)| *score > 0)
                    .collect();
                scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
                scored.into_iter().map(|(_, spec)| spec).collect()
            }
        };
        if shown.is_empty() {
            return format!("No on-demand tool matches. All of them: {}.", self.listing());
        }
        let mut out = String::from("Run one with `tool` (`name`, `args`); `tools` with `names` shows its parameters.\n");
        for spec in shown {
            out.push_str(&format!("- {}: {}\n", spec.name, purpose(&spec.description)));
        }
        out
    }

    fn describe(&self, names: &[String]) -> Result<String, String> {
        let mut out = String::new();
        for name in names {
            let Some(tool) = self.find_any(name) else {
                return Err(format!("There is no tool `{name}` for this agent. On demand: {}.", self.listing()));
            };
            let spec = tool.spec();
            self.learn(&spec.name);
            out.push_str(&format!("## {}\n{}\nParameters: {}\n\n", spec.name, spec.description.trim(), compact(&spec.parameters)));
        }
        Ok(format!("{}Run with `tool`: {{\"name\": \"{}\", \"args\": {{…}}}}.", out, names.first().map_or("", String::as_str)))
    }
}

/// A description's first sentence: what the tool is for.
pub(crate) fn purpose(description: &str) -> String {
    let line = description.trim().lines().next().unwrap_or_default();
    let end = line.find(". ").map_or(line.len(), |at| at + 1);
    let (text, cut) = util::truncate_chars(&line[..end], 160);
    if cut { format!("{text}…") } else { text.into_owned() }
}

fn compact(value: &Json) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// `tools`: list, search and explain the on-demand tools.
struct ListTool(Arc<Gateway>);

impl Tool for ListTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: LIST.into(),
            description: "Your on-demand tools (listed under Tools in your instructions): no arguments lists them \
                          with their purpose, `query` finds them by what they do, `names` shows their full \
                          descriptions and parameters. Run one with `tool`."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words for what you need done" },
                    "names": { "type": "array", "items": { "type": "string" }, "description": "Tools to explain" },
                },
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        let names: Vec<String> = match args.get("names").or_else(|| args.get("name")) {
            Some(Json::Array(list)) => list.iter().filter_map(Json::as_str).map(str::to_owned).collect(),
            Some(Json::String(text)) => text.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect(),
            _ => Vec::new(),
        };
        if !names.is_empty() {
            return match self.0.describe(&names) {
                Ok(text) => util::ok(text),
                Err(error) => util::err(error),
            };
        }
        util::ok(self.0.list(util::str_arg(&args, "query")))
    }
}

/// `tool`: run an on-demand tool by name.
struct RunTool(Arc<Gateway>);

impl Tool for RunTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: RUN.into(),
            description: "Run an on-demand tool (listed under Tools in your instructions) by name, with its own \
                          arguments in `args`: {\"name\": \"browser\", \"args\": {\"op\": \"open\", \"url\": \"…\"}}. \
                          A call missing a required argument returns the tool's parameters."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "The tool to run" },
                    "args": { "type": "object", "description": "Its arguments" },
                },
                "required": ["name"],
            }),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        match self.0.resolve(args) {
            Ok((tool, _, inner)) => tool.tier(&inner),
            Err(_) => ToolTier { tier: Tier::Read, override_reason: None },
        }
    }

    fn tier_in(&self, args: &Json, cwd: &Path) -> ToolTier {
        match self.0.resolve(args) {
            Ok((tool, _, inner)) => tool.tier_in(&inner, cwd),
            Err(_) => ToolTier { tier: Tier::Read, override_reason: None },
        }
    }

    fn concurrency(&self, args: &Json) -> Concurrency {
        self.0.resolve(args).map_or(Concurrency::Shared, |(tool, _, inner)| tool.concurrency(&inner))
    }

    fn delegate(&self, args: &Json) -> Option<(String, Json)> {
        self.0.resolve(args).ok().map(|(_, name, inner)| (name, inner))
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        match self.0.resolve(&args) {
            Ok((tool, _, inner)) => {
                let mut output = tool.run(inner, cx);
                if let Some(note) = self.0.teach(&tool.spec()) {
                    match output.content.iter_mut().find_map(|block| match block {
                        Content::Text { text, .. } => Some(text),
                        _ => None,
                    }) {
                        Some(text) => text.push_str(&note),
                        None => output.content.push(util::text(note.trim_start())),
                    }
                }
                output
            }
            Err(error) => {
                let mut output = util::err(error);
                output.details.error_kind = Some("bad_args");
                output
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;
    use crate::tools::{builtin_tools, testing::Harness};

    fn names(tools: &[Arc<dyn Tool>]) -> Vec<String> {
        tools.iter().map(|tool| tool.spec().name).collect()
    }

    /// The lead's list: its core tools, in their order.
    fn listed() -> Vec<ToolSpec> {
        let tools = builtin_tools();
        CORE.iter().filter_map(|name| tools.iter().find(|tool| tool.spec().name == *name)).map(|tool| tool.spec()).collect()
    }

    fn lead() -> (Vec<Arc<dyn Tool>>, Arc<Gateway>) {
        layout(&listed(), builtin_tools(), None)
    }

    #[test]
    fn every_agent_lists_the_same_tools_and_reaches_the_rest_by_name() {
        let (direct, gateway) = lead();
        assert_eq!(names(&direct), ["read", "write", "edit", "bash", "search", "files", "plan", "ask", "task", "tools", "tool"]);
        let mut expected = vec!["show_image", "lsp", "browser", "web", "service", "build", "memory_recall", "memory_read"];
        if dove_os::desktop::supported() {
            expected.push("computer");
        }
        assert_eq!(gateway.names(), expected);
        // A read-only helper: the same list, schema for schema, then its `yield`;
        // what it wasn't given is refused when called.
        let own: Vec<Arc<dyn Tool>> =
            builtin_tools().into_iter().filter(|tool| ["read", "search", "files"].contains(&&*tool.spec().name)).collect();
        let (helper, gateway) = layout(&listed(), own, Some(Arc::new(crate::tools::yield_::YieldTool::new(None))));
        let specs = |tools: &[Arc<dyn Tool>]| tools.iter().map(|tool| tool.spec()).collect::<Vec<_>>();
        assert_eq!(specs(&helper[..helper.len() - 1]), specs(&direct));
        assert_eq!(names(&helper).last().map(String::as_str), Some("yield"));
        assert!(gateway.names().is_empty());
        let harness = Harness::new();
        let edit = helper.iter().find(|tool| tool.spec().name == "edit").unwrap();
        let refused = harness.run(edit.as_ref(), json!({ "path": "a.rs" }));
        assert!(refused.is_error && harness.text(&refused).starts_with("This agent can't change files"));
        let run = helper.iter().find(|tool| tool.spec().name == RUN).unwrap();
        let through = harness.run(run.as_ref(), json!({ "name": "bash", "args": {} }));
        assert!(through.is_error && harness.text(&through).starts_with("This agent has no shell."), "{}", harness.text(&through));
        let missing = harness.run(run.as_ref(), json!({ "name": "browser" }));
        assert!(harness.text(&missing).contains("On demand: none for this agent."), "{}", harness.text(&missing));
    }

    #[test]
    fn a_tool_call_resolves_to_the_tool_it_names_and_says_what_is_wrong_otherwise() {
        let (direct, gateway) = lead();
        let run = direct.iter().find(|tool| tool.spec().name == RUN).unwrap();
        let start = json!({ "name": "service", "args": { "op": "start", "name": "web", "command": "npm run dev" } });
        assert_eq!(run.delegate(&start), Some(("service".into(), start["args"].clone())));
        assert_eq!(run.tier(&start).tier, Tier::Exec, "approved as the service it starts");
        assert_eq!(run.tier(&json!({ "name": "service", "args": { "op": "logs" } })).tier, Tier::Read);
        // Flat arguments and a core tool through the gateway work too.
        let (tool, name, args) = gateway.resolve(&json!({ "name": "read", "path": "a.txt" })).unwrap();
        assert_eq!((tool.spec().name, name, args), ("read".into(), "read".into(), json!({ "path": "a.txt" })));
        assert_eq!(gateway.resolve(&json!({ "name": "grep", "args": { "query": "x" } })).unwrap().1, "search");

        let harness = Harness::new();
        let unknown = harness.run(run.as_ref(), json!({ "name": "screenshot" }));
        let text = harness.text(&unknown);
        assert!(
            unknown.is_error && text.contains("There is no tool `screenshot` for this agent. On demand: show_image, lsp, browser"),
            "{text}"
        );
        let missing = harness.text(&harness.run(run.as_ref(), json!({ "name": "web" })));
        assert!(missing.starts_with("`web` needs `op` in `args`. Its parameters: {"), "{missing}");
        let unnamed = harness.text(&harness.run(run.as_ref(), json!({ "args": {} })));
        assert!(unnamed.starts_with("`tool` needs `name`"), "{unnamed}");
        assert!(run.delegate(&json!({ "name": "web" })).is_none(), "an incomplete call is the gateway's own error");
    }

    #[test]
    fn tools_lists_finds_and_explains() {
        let (direct, _) = lead();
        let list = direct.iter().find(|tool| tool.spec().name == LIST).unwrap();
        let harness = Harness::new();
        let all = harness.text(&harness.run(list.as_ref(), json!({})));
        assert!(all.contains("\n- browser: ") && all.contains("\n- service: ") && !all.contains("- read:"), "{all}");
        let found = harness.text(&harness.run(list.as_ref(), json!({ "query": "dev server" })));
        assert!(found.lines().nth(1).is_some_and(|line| line.starts_with("- service: ")), "{found}");
        let explained = harness.text(&harness.run(list.as_ref(), json!({ "names": ["build"] })));
        assert!(explained.starts_with("## build\n") && explained.contains("Parameters: {\""), "{explained}");
        let wrong = harness.run(list.as_ref(), json!({ "names": "nope" }));
        assert!(wrong.is_error);
    }

    /// The Discord run's lead called `tool` with `name: "tools"` twice and
    /// got the same error twice: a call by the wrong route now does what it
    /// asks.
    #[test]
    fn tool_runs_tools_a_listed_tool_and_a_wrapped_tool_call() {
        let (direct, gateway) = lead();
        let run = direct.iter().find(|tool| tool.spec().name == RUN).unwrap();
        let harness = Harness::new();
        let call = json!({ "name": "tools", "args": { "names": ["service", "browser"] } });
        assert_eq!(run.delegate(&call), Some((LIST.into(), call["args"].clone())));
        let explained = harness.run(run.as_ref(), call);
        let text = harness.text(&explained);
        assert!(!explained.is_error && text.starts_with("## service\n") && text.contains("## browser\n"), "{text}");
        let listed = harness.text(&harness.run(run.as_ref(), json!({ "name": "tools" })));
        assert!(listed.contains("\n- browser: "), "{listed}");
        // A listed tool by name, and a `tool` call inside another.
        harness.write_file("a.txt", "alpha\n");
        let read = harness.run(run.as_ref(), json!({ "name": "read", "args": { "path": "a.txt" } }));
        assert!(!read.is_error && harness.text(&read).contains("alpha"), "{}", harness.text(&read));
        let wrapped = json!({ "name": "tool", "args": { "name": "read", "args": { "path": "a.txt" } } });
        assert_eq!(gateway.resolve(&wrapped).unwrap().1, "read");
        let read = harness.run(run.as_ref(), wrapped);
        assert!(!read.is_error && harness.text(&read).contains("alpha"), "{}", harness.text(&read));
        // Double-wrapped same-tool envelope (`{"name":"read","args":{"name":"read","args":{...}}}`) unwraps cleanly too.
        let double_same = json!({ "name": "read", "args": { "name": "read", "args": { "path": "a.txt" } } });
        let (_, resolved_name, resolved_args) = gateway.resolve(&double_same).unwrap();
        assert_eq!(resolved_name, "read");
        assert_eq!(resolved_args, json!({ "path": "a.txt" }));
        let read2 = harness.run(run.as_ref(), double_same);
        assert!(!read2.is_error && harness.text(&read2).contains("alpha"), "{}", harness.text(&read2));
        let empty = harness.run(run.as_ref(), json!({ "name": "tool", "args": {} }));
        assert!(empty.is_error && harness.text(&empty).starts_with("`tool` needs `name`"), "{}", harness.text(&empty));
    }

    /// The Discord run's lead drove `browser` through `tool` without its
    /// docs, one op per step: its first run now brings them, once.
    #[test]
    fn a_first_run_through_tool_brings_the_description_once() {
        let (direct, gateway) = lead();
        let run = direct.iter().find(|tool| tool.spec().name == RUN).unwrap();
        let harness = Harness::new();
        let first = harness.text(&harness.run(run.as_ref(), json!({ "name": "web", "args": { "op": "nope" } })));
        assert!(first.contains("[`web`, shown once on its first use: ") && first.ends_with("\nArguments: local, op, url.]"), "{first}");
        let again = harness.text(&harness.run(run.as_ref(), json!({ "name": "web", "args": { "op": "nope" } })));
        assert!(!again.contains("shown once"), "{again}");
        // A listed tool through `tool` carries nothing; one `tools` explained
        // is seen already, and a rebuilt gateway keeps what was seen.
        harness.write_file("a.txt", "alpha\n");
        let read = harness.text(&harness.run(run.as_ref(), json!({ "name": "read", "args": { "path": "a.txt" } })));
        assert!(!read.contains("shown once"), "{read}");
        let list = direct.iter().find(|tool| tool.spec().name == LIST).unwrap();
        harness.run(list.as_ref(), json!({ "names": ["build"] }));
        assert!(gateway.teach(&gateway.find("build").unwrap().spec()).is_none());
        let (_, rebuilt) = lead();
        rebuilt.carry_taught(&gateway);
        assert!(rebuilt.teach(&rebuilt.find("web").unwrap().spec()).is_none());
        let browser = rebuilt.teach(&rebuilt.find("browser").unwrap().spec()).unwrap();
        assert!(
            browser.contains("steps: several ops in one call") && browser.contains("\nArguments: dy, ") && browser.contains(" steps, "),
            "{browser}"
        );
    }

    #[test]
    fn a_purpose_is_the_first_sentence() {
        assert_eq!(purpose("Fetch a page. Then more."), "Fetch a page.");
        assert_eq!(purpose("One line\nsecond"), "One line");
    }

    #[test]
    fn wait_agents_is_listed_directly_after_task_refused_for_workers_and_resolvable_via_gateway() {
        let task_at = CORE.iter().position(|name| *name == "task").expect("task in CORE");
        assert_eq!(CORE.get(task_at + 1), Some(&"wait_agents"), "wait_agents follows task in CORE");

        let hub = crate::subagent::bus::Hub::new();
        let root = hub.join_root(None, None, Arc::new(|_| {}));
        let mut lead_own = builtin_tools();
        lead_own.extend(crate::tools::message::flock_tools(&root, None));
        let mut session_listed: Vec<ToolSpec> =
            CORE.iter().filter_map(|name| lead_own.iter().find(|tool| tool.spec().name == *name)).map(|tool| tool.spec()).collect();
        for name in crate::tools::message::LISTED {
            if let Some(tool) = lead_own.iter().find(|tool| tool.spec().name == name) {
                session_listed.push(tool.spec());
            }
        }

        let (lead_direct, lead_gateway) = layout(&session_listed, lead_own, None);
        let lead_names = names(&lead_direct);
        let direct_task_at = lead_names.iter().position(|name| name == "task").expect("task listed");
        assert_eq!(lead_names.get(direct_task_at + 1).map(String::as_str), Some("wait_agents"), "{lead_names:?}");
        assert!(!lead_gateway.names().iter().any(|name| name == "wait_agents"), "wait_agents stays out of on-demand");

        // Gateway backwards compatibility: `tool(name: "wait_agents", args: {})` still resolves via `find_any`.
        let (resolved_tool, resolved_name, resolved_args) =
            lead_gateway.resolve(&json!({ "name": "wait_agents", "args": {} })).expect("gateway resolves listed wait_agents");
        assert_eq!((resolved_tool.spec().name, resolved_name, resolved_args), ("wait_agents".into(), "wait_agents".into(), json!({})));
        assert!(lead_gateway.teach(&resolved_tool.spec()).is_none(), "listed tool carries no one-time teach note");

        // A worker without `task` or `wait_agents` keeps the exact same listed ToolSpec prefix (cache parity)
        // and refuses `wait_agents` both directly and via the `tool` gateway.
        let worker_seat = root.join_child("Worker1", "worker", "fake/m1", None);
        let mut worker_own: Vec<Arc<dyn Tool>> =
            builtin_tools().into_iter().filter(|tool| ["read", "search", "files"].contains(&tool.spec().name.as_str())).collect();
        worker_own
            .extend(crate::tools::message::flock_tools(&worker_seat, None).into_iter().filter(|tool| tool.spec().name != "wait_agents"));
        let (worker_direct, worker_gateway) =
            layout(&session_listed, worker_own, Some(Arc::new(crate::tools::yield_::YieldTool::new(None))));
        let specs = |tools: &[Arc<dyn Tool>]| tools.iter().map(|tool| tool.spec()).collect::<Vec<_>>();
        assert_eq!(specs(&worker_direct[..worker_direct.len() - 1]), specs(&lead_direct));
        assert!(!worker_gateway.names().iter().any(|name| name == "wait_agents"));

        let harness = Harness::new();
        let direct_wait = worker_direct.iter().find(|tool| tool.spec().name == "wait_agents").unwrap();
        let refused_direct = harness.run(direct_wait.as_ref(), json!({}));
        assert!(refused_direct.is_error);
        assert_eq!(refused_direct.details.error_kind, Some("not_granted"));
        assert_eq!(harness.text(&refused_direct), "This agent has no workers to wait on.");

        let run = worker_direct.iter().find(|tool| tool.spec().name == RUN).unwrap();
        let refused_gateway = harness.run(run.as_ref(), json!({ "name": "wait_agents", "args": {} }));
        assert!(refused_gateway.is_error);
        assert_eq!(refused_gateway.details.error_kind, Some("not_granted"));
        assert_eq!(harness.text(&refused_gateway), "This agent has no workers to wait on.");
    }

    #[test]
    fn refused_placeholder_reports_is_refused_and_presented_delegates() {
        let (lead_direct, _) = lead();
        let lead_task = lead_direct.iter().find(|tool| tool.spec().name == "task").unwrap();
        assert!(!lead_task.is_refused(), "lead's granted task tool is not refused");

        // A worker without `task` receives a `Refused` placeholder under the lead's schema.
        let own: Vec<Arc<dyn Tool>> =
            builtin_tools().into_iter().filter(|tool| ["read", "search", "files"].contains(&tool.spec().name.as_str())).collect();
        let (worker_direct, _) = layout(&listed(), own, None);
        let worker_task = worker_direct.iter().find(|tool| tool.spec().name == "task").unwrap();
        let worker_read = worker_direct.iter().find(|tool| tool.spec().name == "read").unwrap();
        assert!(worker_task.is_refused(), "ungranted listed task tool must report is_refused");
        assert!(!worker_read.is_refused(), "granted read tool must not report is_refused");

        // A granted tool shown under a different listed schema (`Presented`) delegates `is_refused`.
        let mut alt_listed = listed();
        let listed_task = alt_listed.iter_mut().find(|spec| spec.name == "task").unwrap();
        listed_task.description.push_str(" (lead schema)");
        let (presented_direct, _) = layout(&alt_listed, builtin_tools(), None);
        let presented_task = presented_direct.iter().find(|tool| tool.spec().name == "task").unwrap();
        assert!(!presented_task.is_refused(), "Presented wrapping a granted TaskTool must not report is_refused");
    }
}
